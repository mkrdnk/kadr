use super::*;
use kadr_core::catalog::{Episode, MediaKind};
use kadr_storage::{DownloadCopy, DownloadStatus};

const MIB: usize = 1024 * 1024;

fn media(number: u32, kind: MediaKind) -> Media {
    let episodes = if kind == MediaKind::Series {
        [1, 2]
            .into_iter()
            .map(|number| Episode {
                season: 1,
                number,
                title: format!("Fixture episode {number}"),
                description: String::new(),
                runtime_minutes: None,
                screenshot_url: None,
            })
            .collect()
    } else {
        Vec::new()
    };
    Media {
        id: format!(
            "trakt:{}:{number}",
            if kind == MediaKind::Series {
                "show"
            } else {
                "movie"
            }
        ),
        title: format!("Download fixture {number}"),
        original_title: None,
        year: Some(2025),
        external: Default::default(),
        runtime_minutes: None,
        aired_episodes: None,
        rating_tenths: None,
        genres: Vec::new(),
        certification: None,
        external_ratings: Vec::new(),
        kind,
        description: String::new(),
        poster_url: None,
        backdrop_url: None,
        episodes,
        attribution: "Trakt".into(),
        license: None,
        source_page: String::new(),
    }
}

fn target(media: &Media, episode: Option<(u16, u16)>) -> PlaybackTarget {
    PlaybackTarget {
        media_id: MediaId::new(&media.id).unwrap(),
        episode: episode.map(|(season, number)| EpisodeKey::new(season, number).unwrap()),
    }
}

fn enqueue(app: &mut App, media: &Media, origin: &HttpOrigin, episode: Option<(u16, u16)>) {
    enqueue_source(
        app,
        media,
        ManualSource::parse_link(&format!("http://{}/own.mp4", origin.address)).unwrap(),
        episode,
    );
}

fn enqueue_source(app: &mut App, media: &Media, source: ManualSource, episode: Option<(u16, u16)>) {
    app.command(Command::EnqueueFixtureDownload {
        media: Box::new(media.clone()),
        source,
        episode,
    });
    succeed(app);
}

fn succeed(app: &mut App) {
    match app.wait("managed download command accepted", |event| {
        matches!(event, Event::DownloadAction(_))
    }) {
        Event::DownloadAction(Ok(())) => {}
        Event::DownloadAction(Err(message)) => panic!("managed download action failed: {message}"),
        _ => unreachable!(),
    }
}

fn item(app: &mut App, media: &Media, matches: impl Fn(&DownloadItem) -> bool) -> DownloadItem {
    app.command(Command::RefreshDownloads);
    match app.wait("managed download snapshot", |event| {
        matches!(event, Event::Downloads(view) if view.titles.iter()
            .find(|title| title.media.id == media.id)
            .is_some_and(|title| title.items.iter().any(&matches)))
    }) {
        Event::Downloads(view) => view
            .titles
            .into_iter()
            .find(|title| title.media.id == media.id)
            .unwrap()
            .items
            .into_iter()
            .find(matches)
            .unwrap(),
        _ => unreachable!(),
    }
}

fn copy(storage: &Storage, media: &Media, episode: Option<(u16, u16)>) -> DownloadCopy {
    storage
        .download_copy(&target(media, episode))
        .unwrap()
        .unwrap()
}

fn clear_preview(app: &mut App) -> DownloadRemoval {
    app.command(Command::PreviewClearDownloads);
    match app.wait("authoritative ready copy confirmation", |event| {
        matches!(event, Event::DownloadClearPreview(_))
    }) {
        Event::DownloadClearPreview(Ok(preview)) => preview,
        Event::DownloadClearPreview(Err(message)) => panic!("{message}"),
        _ => unreachable!(),
    }
}

#[test]
fn paused_job_retains_verified_prefix_and_original_folder_across_restarts() {
    let workspace = tempfile::tempdir().unwrap();
    let paths = paths(workspace.path());
    let bytes = vec![42; 7 * MIB + 17];
    let slow = HttpOrigin::new(bytes.clone(), HttpBehavior::SlowRanges);
    let quick = HttpOrigin::new(vec![3; 7], HttpBehavior::IgnoresRanges);
    let first = media(100, MediaKind::Movie);
    let second = media(101, MediaKind::Movie);
    let storage = Storage::open_default(&paths).unwrap();
    let mut app = App::start(&paths);
    app.ready();

    enqueue(&mut app, &first, &slow, None);
    let starting = item(&mut app, &first, |item| {
        item.state == DownloadState::Downloading && item.verified_bytes > 0
    });
    app.command(Command::PauseDownload(starting.id));
    succeed(&mut app);
    let pause = item(&mut app, &first, |item| item.state == DownloadState::Paused);
    assert!(pause.verified_bytes >= starting.verified_bytes);
    assert_eq!(
        storage.download_job(starting.id).unwrap().unwrap().status,
        DownloadStatus::Paused
    );

    let new_root = workspace.path().join("chosen");
    fs::create_dir(&new_root).unwrap();
    app.command(Command::PatchSettings {
        request: 19,
        patch: SettingsPatch::DownloadsDirectory(Some(new_root.clone())),
    });
    app.wait("destination persisted", |event| matches!(event, Event::SettingsResult(result)
        if result.request == 19 && result.result.is_ok() && result.state.settings.downloads_directory.as_ref() == Some(&new_root)));
    enqueue(&mut app, &second, &quick, None);
    item(&mut app, &second, |item| item.state == DownloadState::Ready);
    assert_eq!(copy(&storage, &second, None).root, new_root);
    app.finish();

    let mut app = App::start(&paths);
    app.ready();
    let reopened = item(&mut app, &first, |item| item.state == DownloadState::Paused);
    assert_eq!(reopened, pause);
    let requests = slow.conditional.load(Ordering::Relaxed);
    app.command(Command::ResumeDownload(reopened.id));
    succeed(&mut app);
    item(&mut app, &first, |item| {
        item.state == DownloadState::Downloading && item.verified_bytes > pause.verified_bytes
    });
    app.finish();
    let durable = storage.download_job(reopened.id).unwrap().unwrap();
    assert_eq!(durable.status, DownloadStatus::Queued);
    assert!(durable.progress.verified_bytes > pause.verified_bytes);
    assert!(slow.conditional.load(Ordering::Relaxed) > requests);

    let remaining_requests = slow.conditional.load(Ordering::Relaxed);
    let mut app = App::start(&paths);
    app.ready();
    let completed = item(&mut app, &first, |item| item.state == DownloadState::Ready);
    assert_eq!(completed.id, reopened.id);
    assert_eq!(completed.total_bytes, Some(bytes.len() as u64));
    let expected_requests =
        ((bytes.len() as u64 - durable.progress.verified_bytes).div_ceil(MIB as u64)) as usize;
    assert_eq!(
        slow.conditional.load(Ordering::Relaxed) - remaining_requests,
        expected_requests
    );
    let ready = copy(&storage, &first, None);
    assert_eq!(ready.root, paths.downloads_dir());
    assert_eq!(fs::read(ready.path).unwrap(), bytes);
    app.finish();
}

#[test]
fn failure_releases_slot_and_retry_cancel_clean_up_managed_paths() {
    let workspace = tempfile::tempdir().unwrap();
    let paths = paths(workspace.path());
    let storage = Storage::open_default(&paths).unwrap();
    let flaky = HttpOrigin::new(vec![31; 31], HttpBehavior::FailFirstRange);
    let slow = HttpOrigin::new(vec![83; 5 * MIB], HttpBehavior::SlowRanges);
    let first = media(102, MediaKind::Movie);
    let second = media(103, MediaKind::Movie);
    let mut app = App::start(&paths);
    app.ready();

    enqueue(&mut app, &first, &flaky, None);
    enqueue(&mut app, &second, &slow, None);
    let failure = item(&mut app, &first, |item| {
        matches!(item.state, DownloadState::Failed(_))
    });
    let active = item(&mut app, &second, |item| {
        item.state == DownloadState::Downloading && item.verified_bytes > 0
    });
    app.command(Command::RetryDownload(failure.id));
    succeed(&mut app);
    assert_eq!(
        item(&mut app, &first, |item| item.state == DownloadState::Queued).id,
        failure.id
    );
    let incomplete = storage.download_job(active.id).unwrap().unwrap();
    assert!(incomplete.location.work_dir.is_dir());
    app.command(Command::CancelDownload(active.id));
    succeed(&mut app);
    let ready = item(&mut app, &first, |item| item.state == DownloadState::Ready);
    assert_eq!(ready.id, failure.id);
    assert_eq!(
        fs::read(copy(&storage, &first, None).path).unwrap(),
        vec![31; 31]
    );
    app.until(WAIT, "cancelled private work removed", || {
        !incomplete.location.work_dir.exists()
    });
    assert!(!incomplete.location.output_path.exists());
    assert!(
        storage
            .download_media(&target(&second, None).media_id)
            .unwrap()
            .is_none()
    );
    app.finish();
}

#[test]
fn a_full_http_response_reports_live_bytes_without_persisting_an_unusable_prefix() {
    let workspace = tempfile::tempdir().unwrap();
    let paths = paths(workspace.path());
    let storage = Storage::open_default(&paths).unwrap();
    let source = HttpOrigin::new(vec![10; 6 * MIB], HttpBehavior::SlowFullResponse);
    let movie = media(110, MediaKind::Movie);
    let mut app = App::start(&paths);
    app.ready();
    enqueue(&mut app, &movie, &source, None);
    let live = item(&mut app, &movie, |item| {
        item.state == DownloadState::Downloading && item.verified_bytes > 0
    });
    app.command(Command::PauseDownload(live.id));
    succeed(&mut app);
    let paused = item(&mut app, &movie, |item| item.state == DownloadState::Paused);
    assert_eq!(paused.verified_bytes, 0);
    assert_eq!(paused.total_bytes, Some(6 * MIB as u64));
    app.finish();
    let job = storage.download_job(live.id).unwrap().unwrap();
    assert_eq!(job.progress.verified_bytes, 0);
    assert_eq!(job.status, DownloadStatus::Paused);
    assert_eq!(
        fs::metadata(job.location.work_dir.join("video.part"))
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn replacement_and_exact_ready_bulk_removal_keep_other_jobs_exports_and_history() {
    let workspace = tempfile::tempdir().unwrap();
    let paths = paths(workspace.path());
    let mut storage = Storage::open_default(&paths).unwrap();
    let old = HttpOrigin::new(vec![1; 19], HttpBehavior::Stable);
    let new = HttpOrigin::new(vec![2; 4 * MIB], HttpBehavior::SlowRanges);
    let film = media(104, MediaKind::Movie);
    let series = media(105, MediaKind::Series);
    let mut app = App::start(&paths);
    app.ready();
    enqueue(&mut app, &film, &old, None);
    let old_item = item(&mut app, &film, |item| item.state == DownloadState::Ready);
    let old_copy = copy(&storage, &film, None);
    let played = progress(
        &ManualSource::parse_link(&old.url()).unwrap(),
        target(&film, None),
        19.0,
        100,
    );
    storage.save_progress(&played).unwrap();
    let exported_path = workspace.path().join("user-export.mp4");
    fs::write(&exported_path, b"export").unwrap();
    storage
        .save_saved_file(&SavedFile {
            target: played.target.clone(),
            path: exported_path.clone(),
            saved_at: 300,
        })
        .unwrap();
    enqueue(&mut app, &film, &new, None);
    let replacing = item(&mut app, &film, |item| {
        item.state == DownloadState::Downloading
    });
    assert_eq!(copy(&storage, &film, None).id, old_item.id);
    assert_eq!(fs::read(&old_copy.path).unwrap(), vec![1; 19]);
    let stale = clear_preview(&mut app);
    assert_eq!((stale.films, stale.episodes, stale.bytes), (1, 0, 19));
    item(&mut app, &film, |item| {
        item.id == replacing.id && item.state == DownloadState::Ready
    });
    app.command(Command::ClearDownloads(stale));
    app.wait("stale confirmation rejected", |event| {
        matches!(event, Event::DownloadClearResult(Err(_)))
    });
    assert_eq!(copy(&storage, &film, None).id, replacing.id);
    app.until(WAIT, "only new ready output remains", || {
        !old_copy.path.exists()
    });

    enqueue(&mut app, &series, &old, Some((1, 1)));
    item(&mut app, &series, |item| item.state == DownloadState::Ready);
    enqueue(&mut app, &series, &new, Some((1, 2)));
    let queued = item(&mut app, &series, |item| {
        item.state == DownloadState::Downloading
    });
    app.command(Command::PauseDownload(queued.id));
    succeed(&mut app);
    let confirmed = clear_preview(&mut app);
    assert_eq!(
        (confirmed.films, confirmed.episodes, confirmed.bytes),
        (1, 1, 4 * MIB as u64 + 19)
    );
    let film_copy = copy(&storage, &film, None);
    let episode_copy = copy(&storage, &series, Some((1, 1)));
    app.command(Command::ClearDownloads(confirmed));
    app.wait("confirmed bulk deletion succeeded", |event| {
        matches!(event, Event::DownloadClearResult(Ok(())))
    });
    app.until(WAIT, "ready files only removed", || {
        !film_copy.path.exists() && !episode_copy.path.exists()
    });
    assert!(storage.download_copies().unwrap().is_empty());
    assert!(storage.download_job(queued.id).unwrap().is_some());
    assert!(
        storage
            .download_media(&target(&series, None).media_id)
            .unwrap()
            .is_some()
    );
    assert!(
        storage
            .download_media(&target(&film, None).media_id)
            .unwrap()
            .is_none()
    );
    assert_eq!(storage.load_progress(&played.target).unwrap(), Some(played));
    assert_eq!(fs::read(exported_path).unwrap(), b"export");
    app.finish();
}

#[test]
fn an_unmounted_destination_keeps_its_snapshot_and_recovers_on_return() {
    let workspace = tempfile::tempdir().unwrap();
    let paths = paths(workspace.path());
    let film = media(106, MediaKind::Movie);
    let storage = Storage::open_default(&paths).unwrap();
    let origin = HttpOrigin::new(vec![7; 17], HttpBehavior::Stable);
    let mut app = App::start(&paths);
    app.ready();
    enqueue(&mut app, &film, &origin, None);
    let ready = item(&mut app, &film, |item| item.state == DownloadState::Ready);
    app.finish();
    drop(origin);
    let offline = workspace.path().join("unmounted");
    fs::rename(paths.downloads_dir(), &offline).unwrap();
    fs::create_dir(paths.downloads_dir()).unwrap();

    let mut app = App::start(&paths);
    app.ready();
    let missing = item(&mut app, &film, |item| item.state == DownloadState::Missing);
    assert_eq!(missing.id, ready.id);
    app.command(Command::PreviewClearDownloads);
    app.wait("offline volume blocks ready-file deletion", |event| {
        matches!(event, Event::DownloadClearPreview(Err(_)))
    });
    assert_eq!(
        storage
            .download_media(&target(&film, None).media_id)
            .unwrap(),
        Some(film.clone())
    );
    assert_eq!(fs::read_dir(paths.downloads_dir()).unwrap().count(), 0);
    app.command(Command::OpenMediaDetails {
        id: film.id.clone(),
        request: 71,
    });
    app.wait("offline stored Trakt details", |event| {
        matches!(event, Event::MediaDetails { request: 71, result: Ok(opened) } if *opened.media == film)
    });
    fs::remove_dir(paths.downloads_dir()).unwrap();
    fs::rename(&offline, paths.downloads_dir()).unwrap();
    assert_eq!(
        item(&mut app, &film, |item| item.state == DownloadState::Ready).id,
        ready.id
    );
    app.finish();
}

#[test]
fn downloaded_series_opens_as_one_card_offline() {
    let workspace = tempfile::tempdir().unwrap();
    let paths = paths(workspace.path());
    let series = media(1061, MediaKind::Series);
    let mut app = App::start(&paths);
    app.ready();
    for number in [1, 2] {
        let origin = HttpOrigin::new(vec![1; 19], HttpBehavior::Stable);
        enqueue(&mut app, &series, &origin, Some((1, number)));
        item(&mut app, &series, |item| {
            item.state == DownloadState::Ready && item.episode.is_some_and(|ep| ep.number == number)
        });
    }
    app.finish();

    let mut app = App::start(&paths);
    app.ready();
    app.command(Command::OpenCollection(series.id.clone()));
    app.wait("series card with both downloaded episodes", |event| {
        matches!(event, Event::MediaSelected { media: Some(media), episode: None, .. }
            if media.id == series.id && media.episodes.len() == 2)
    });
    app.command(Command::SelectEpisode(1, 2));
    app.selected();
    app.finish();
}

#[test]
#[ignore = "requires installed ffmpeg and mpv/headless IPC"]
fn real_managed_copy_plays_and_resumes_offline_after_cold_restart() {
    let workspace = tempfile::tempdir().unwrap();
    let paths = paths(workspace.path());
    let film = media(107, MediaKind::Movie);
    let bytes = generate_video(&workspace.path().join("generated.mp4"));
    let origin = HttpOrigin::new(bytes, HttpBehavior::Stable);
    let mut storage = Storage::open_default(&paths).unwrap();
    let mut app = App::start(&paths);
    app.ready();
    enqueue(&mut app, &film, &origin, None);
    let ready = item(&mut app, &film, |item| item.state == DownloadState::Ready);
    let target = target(&film, None);
    let history = progress(
        &ManualSource::parse_link(&origin.url()).unwrap(),
        target.clone(),
        8.0,
        100,
    );
    storage.save_progress(&history).unwrap();
    app.finish();
    drop(origin);

    let mut app = App::start(&paths);
    app.ready();
    app.command(Command::OpenMediaDetails {
        id: film.id.clone(),
        request: 72,
    });
    app.wait("cold offline card", |event| matches!(event, Event::MediaDetails { request: 72, result: Ok(opened) } if *opened.media == film));
    app.selected();
    app.command(Command::Play { resume: true });
    app.wait("normal card launched the managed file", |event| {
        matches!(event, Event::PlaybackActive(true))
    });
    assert!(measured(&storage, &target, 8.25).position_seconds < 14.0);
    app.stopped();
    app.command(Command::LaunchPlayback {
        input: crate::PlaybackInput::Download(ready.id),
        player: PlayerPreference::Mpv,
        overrides: PlaybackOverrides::default(),
        resume: true,
    });
    app.wait("exact download ID launched the managed file", |event| {
        matches!(event, Event::PlaybackActive(true))
    });
    assert!(storage.saved_file(&target).unwrap().is_none());
    app.stopped();
    app.finish();
}

#[test]
fn managed_torrent_copies_only_the_selected_verified_file() {
    use kadr_torrent::engine::{EngineOptions, RateLimit as TorrentRate};

    let workspace = tempfile::tempdir().unwrap();
    let paths = paths(workspace.path());
    let bytes = vec![45; 97_777];
    let neighbor = vec![72; 81_111];
    let filename = "Owned.S01E01.mp4";
    let next_name = "Owned.S01E02.mp4";
    let metadata = metainfo(
        &[(filename, bytes.clone()), (next_name, neighbor.clone())],
        true,
    );
    let seed_root = workspace.path().join("seed");
    let seed_files = seed_root.join("owned-series");
    fs::create_dir_all(&seed_files).unwrap();
    fs::write(seed_files.join(filename), &bytes).unwrap();
    fs::write(seed_files.join(next_name), &neighbor).unwrap();
    let seed = LocalSeed::start(&seed_root, metadata.clone());
    let torrent_path = workspace.path().join("exact.torrent");
    fs::write(&torrent_path, metadata).unwrap();

    let options = EngineOptions {
        network_enabled: true,
        discovery_enabled: false,
        initial_peers: vec![seed.address()],
        download_limit: TorrentRate::Unlimited,
        upload_limit: TorrentRate::Paused,
        peer_limit: 1,
    };
    let (backend, events) =
        Engine::start_with_network(Some(paths.clone()), true, Some(options)).unwrap();
    let mut app = App { backend, events };
    app.ready();
    app.command(Command::PatchSettings {
        request: 21,
        patch: SettingsPatch::TorrentsEnabled(true),
    });
    app.wait("BitTorrent consent for owned peer", |event| matches!(event, Event::SettingsResult(result) if result.request == 21 && result.result.is_ok()));
    let series = media(108, MediaKind::Series);
    enqueue_source(
        &mut app,
        &series,
        ManualSource::torrent_file(torrent_path).unwrap(),
        Some((1, 1)),
    );
    let item = item(&mut app, &series, |item| item.state == DownloadState::Ready);
    assert_eq!(
        item.episode,
        Some(LibraryEpisode {
            season: 1,
            number: 1
        })
    );
    let storage = Storage::open_default(&paths).unwrap();
    let ready = copy(&storage, &series, Some((1, 1)));
    assert_eq!(ready.bytes, bytes.len() as u64);
    assert_eq!(fs::read(&ready.path).unwrap(), bytes);
    app.command(Command::RemoveDownloads(DownloadTarget::Episode {
        media_id: series.id.clone(),
        season: 1,
        episode: 1,
    }));
    succeed(&mut app);
    assert!(!ready.path.exists());
    app.finish();
}

#[test]
fn a_replaced_local_torrent_cannot_change_a_queued_target() {
    let workspace = tempfile::tempdir().unwrap();
    let paths = paths(workspace.path());
    let torrent_path = workspace.path().join("pin.torrent");
    let first = metainfo(&[("Owned.mp4", vec![18; 10_000])], true);
    let different = metainfo(&[("Owned.mp4", vec![19; 10_000])], true);
    fs::write(&torrent_path, first).unwrap();
    let mut app = App::start(&paths);
    app.ready();
    for (request, patch) in [
        (31, SettingsPatch::Download(RateLimit::Paused)),
        (32, SettingsPatch::TorrentsEnabled(true)),
    ] {
        app.command(Command::PatchSettings { request, patch });
        app.wait("saved network setting", |event| {
            matches!(event, Event::SettingsResult(result)
            if result.request == request && result.result.is_ok())
        });
    }
    let movie = media(109, MediaKind::Movie);
    enqueue_source(
        &mut app,
        &movie,
        ManualSource::torrent_file(torrent_path.clone()).unwrap(),
        None,
    );
    let pending = item(&mut app, &movie, |item| item.state == DownloadState::Queued);
    fs::write(torrent_path, different).unwrap();
    app.command(Command::PatchSettings {
        request: 33,
        patch: SettingsPatch::Download(RateLimit::Unlimited),
    });
    app.wait("download rate resumed", |event| {
        matches!(event, Event::SettingsResult(result)
        if result.request == 33 && result.result.is_ok())
    });
    assert_eq!(
        item(&mut app, &movie, |item| item.state
            == DownloadState::Failed(DownloadFailure::SourceChanged))
        .id,
        pending.id
    );
    let storage = Storage::open_default(&paths).unwrap();
    let unchanged = storage.download_job(pending.id).unwrap().unwrap();
    assert!(!unchanged.location.work_dir.join("torrent").exists());
    app.finish();
}

fn open_picker_card(app: &mut App, media: &Media, release_dates: &[(u16, i64)]) {
    app.command(Command::OpenFixtureDownloadDetails(Box::new(
        kadr_catalog::MediaDetails {
            media: media.clone(),
            episode_airings: Some(
                release_dates
                    .iter()
                    .map(|(number, first_aired_at)| kadr_catalog::EpisodeAiring {
                        season: 1,
                        number: *number,
                        first_aired_at: *first_aired_at,
                    })
                    .collect(),
            ),
        },
    )));
    app.wait("opened Trakt card", |event| {
        matches!(event,
        Event::MediaSelected { media: Some(opened), .. } if opened.id == media.id)
    });
}

fn picker_options(
    app: &mut App,
    request: u64,
    media: &Media,
    selection: DownloadSelection,
) -> (DiscoveryStamp, DownloadSourceOptions) {
    app.command(Command::FindDownloadSources {
        request,
        media_id: media.id.clone(),
        selection,
    });
    let Event::DownloadSourceOptions { stamp, state, .. } = app.wait("download source choices", |event| {
        matches!(event, Event::DownloadSourceOptions { request: id, state: AsyncState::Ready(_) | AsyncState::Error(_), .. } if *id == request)
    }) else { unreachable!() };
    match state {
        AsyncState::Ready(options) => (stamp, options),
        AsyncState::Error(message) => panic!("{message}"),
        AsyncState::Loading => unreachable!(),
    }
}

fn picker_review(
    app: &mut App,
    request: u64,
    choices: Vec<usize>,
) -> (DiscoveryStamp, AsyncState<DownloadSourceReview>) {
    app.command(Command::PrepareDownload { request, choices });
    let Event::DownloadSourceReview { stamp, state, .. } = app.wait("reviewed download targets", |event| {
        matches!(event, Event::DownloadSourceReview { request: id, state: AsyncState::Ready(_) | AsyncState::Error(_), .. } if *id == request)
    }) else { unreachable!() };
    (stamp, state)
}

fn picker_confirm(app: &mut App, request: u64, confirmation: u64) -> Vec<DownloadId> {
    app.command(Command::ConfirmDownload {
        request,
        confirmation,
    });
    match app.wait("confirmed download enqueue", |event| {
        matches!(event,
        Event::DownloadEnqueueResult { request: id, .. } if *id == request)
    }) {
        Event::DownloadEnqueueResult { result, .. } => result.unwrap(),
        _ => unreachable!(),
    }
}

fn bind_picker_source(
    storage: &mut Storage,
    media: &Media,
    number: Option<u16>,
    source: &StoredSource,
) {
    let source_id = source.source_id().unwrap();
    let target = target(media, number.map(|number| (1, number)));
    storage.save_source(&source_id, source).unwrap();
    storage.link_source(&target, &source_id).unwrap();
}

fn picker_app(paths: &AppPaths, torrents_enabled: bool) -> App {
    let mut storage = Storage::open_default(paths).unwrap();
    let mut settings = storage.load_settings().unwrap();
    settings.network.torrents_enabled = torrents_enabled;
    settings.catalog_enabled = false;
    storage.save_settings(&settings).unwrap();
    let (backend, events) = Engine::start_with_network(
        Some(paths.clone()),
        true,
        Some(kadr_torrent::engine::EngineOptions {
            discovery_enabled: false,
            ..Default::default()
        }),
    )
    .unwrap();
    let mut app = App { backend, events };
    app.ready();
    app
}

fn write_picker_torrent(root: &Path, name: &str, files: &[&str]) -> StoredSource {
    let path = root.join(name);
    let payloads = files
        .iter()
        .enumerate()
        .map(|(index, filename)| (*filename, vec![u8::try_from(index).unwrap(); 16 * 1024]))
        .collect::<Vec<_>>();
    fs::write(&path, metainfo(&payloads, false)).unwrap();
    StoredSource::TorrentFile {
        path,
        file_id: None,
    }
}

#[test]
fn source_picker_film_confirms_exact_http_without_opening_playback() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let playback = HttpOrigin::new(vec![2; 2 * MIB], HttpBehavior::Stable);
    let download = HttpOrigin::new(vec![9; 8192], HttpBehavior::Stable);
    let movie = media(210, MediaKind::Movie);
    let mut app = picker_app(&paths, false);
    open_picker_card(&mut app, &movie, &[]);
    app.command(Command::SelectSource(
        ManualSource::parse_link(&format!("http://{}/playing.mp4", playback.address)).unwrap(),
    ));
    app.selected();
    // The current explicit binding takes precedence over a stale database
    // attachment. The picker leaves the existing playback selection alone.
    let mut storage = Storage::open_default(&paths).unwrap();
    bind_picker_source(
        &mut storage,
        &movie,
        None,
        &StoredSource::Link(format!("http://{}/other.mp4", download.address)),
    );
    let (options_stamp, options) = picker_options(&mut app, 1, &movie, DownloadSelection::Film);
    assert!(options.common.is_empty());
    assert_eq!(options.targets.len(), 1);
    assert_eq!(options.targets[0].episode, None);
    assert_eq!(options.targets[0].sources[0].title, movie.title);
    assert!(options_stamp.is_current());
    let (_, review) = picker_review(&mut app, 1, vec![options.targets[0].sources[0].index]);
    let AsyncState::Ready(review) = review else {
        panic!("film review missing")
    };
    assert_eq!(review.ready, vec![None]);
    assert!(review.replacements.is_empty());
    assert!(storage.download_jobs().unwrap().is_empty());
    assert_eq!(playback.heads.load(Ordering::Relaxed), 0);
    assert_eq!(playback.ranges.load(Ordering::Relaxed), 0);
    assert_eq!(picker_confirm(&mut app, 1, review.confirmation).len(), 1);
    let ready = item(&mut app, &movie, |item| item.state == DownloadState::Ready);
    assert_eq!(ready.total_bytes, Some(2 * MIB as u64));
    let copied = copy(&storage, &movie, None);
    assert_eq!(fs::read(copied.path).unwrap(), vec![2; 2 * MIB]);
    assert!(playback.ranges.load(Ordering::Relaxed) > 0);
    assert_eq!(download.heads.load(Ordering::Relaxed), 0);
    assert_eq!(download.ranges.load(Ordering::Relaxed), 0);
    app.finish();
}

#[test]
fn source_picker_commits_exact_common_season_files_and_skips_pending_targets() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let series = media(211, MediaKind::Series);
    let torrent = write_picker_torrent(
        root.path(),
        "pack.torrent",
        &["Show.S01E02.mkv", "Extras.txt", "Show.S01E01.mp4"],
    );
    let mut app = picker_app(&paths, true);
    open_picker_card(&mut app, &series, &[(1, 0), (2, 0)]);
    let mut storage = Storage::open_default(&paths).unwrap();
    bind_picker_source(&mut storage, &series, Some(1), &torrent);
    bind_picker_source(&mut storage, &series, Some(2), &torrent);

    let (_, options) = picker_options(
        &mut app,
        1,
        &series,
        DownloadSelection::Season { season: 1 },
    );
    assert_eq!(options.targets.len(), 2);
    assert_eq!(options.common.len(), 1);
    let (_, review) = picker_review(&mut app, 1, vec![options.common[0].index]);
    let AsyncState::Ready(review) = review else {
        panic!("season review missing")
    };
    assert_eq!(
        review.ready,
        vec![
            Some(LibraryEpisode {
                season: 1,
                number: 1
            }),
            Some(LibraryEpisode {
                season: 1,
                number: 2
            }),
        ]
    );
    let ids = picker_confirm(&mut app, 1, review.confirmation);
    assert_eq!(ids.len(), 2);
    let jobs = storage.download_jobs().unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].target.episode.unwrap().episode, 1);
    assert_eq!(jobs[0].source.file_id(), Some(2));
    assert_eq!(jobs[1].target.episode.unwrap().episode, 2);
    assert_eq!(jobs[1].source.file_id(), Some(0));

    let (_, options) = picker_options(
        &mut app,
        2,
        &series,
        DownloadSelection::Season { season: 1 },
    );
    assert!(options.targets.is_empty());
    assert_eq!(options.issues.len(), 2);
    assert!(
        options
            .issues
            .iter()
            .all(|issue| issue.message.contains("в очереди"))
    );
    app.finish();
}

#[test]
fn source_picker_reports_ambiguous_and_unreleased_episodes_before_partial_confirmation() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let mut series = media(212, MediaKind::Series);
    for number in [3, 4] {
        let mut episode = series.episodes[0].clone();
        episode.number = number;
        series.episodes.push(episode);
    }
    let ambiguous_pack = write_picker_torrent(
        root.path(),
        "pack.torrent",
        &[
            "Show.S01E01.mkv",
            "Show.S01E02.mkv",
            "Alt.S01E02.mp4",
            "Show.S01E02-E03.mkv",
        ],
    );
    let mut app = picker_app(&paths, true);
    open_picker_card(&mut app, &series, &[(1, 0), (2, 0), (3, i64::MAX)]);
    let mut storage = Storage::open_default(&paths).unwrap();
    bind_picker_source(&mut storage, &series, Some(1), &ambiguous_pack);
    bind_picker_source(&mut storage, &series, Some(2), &ambiguous_pack);
    let (_, options) = picker_options(
        &mut app,
        1,
        &series,
        DownloadSelection::Season { season: 1 },
    );
    assert_eq!(options.targets.len(), 2);
    assert!(options.common.is_empty());
    assert!(
        options
            .issues
            .iter()
            .any(|issue| issue.episode.unwrap().number == 3
                && issue.message.contains("ещё не вышел"))
    );
    assert!(options.issues.iter().any(
        |issue| issue.episode.unwrap().number == 4 && issue.message.contains("не указал дату")
    ));

    let choices = options
        .targets
        .iter()
        .map(|target| target.sources[0].index)
        .collect();
    let (_, review) = picker_review(&mut app, 1, choices);
    let AsyncState::Ready(review) = review else {
        panic!("partial review missing")
    };
    assert_eq!(
        review.ready,
        vec![Some(LibraryEpisode {
            season: 1,
            number: 1
        })]
    );
    assert!(
        review
            .issues
            .iter()
            .any(|issue| issue.episode.unwrap().number == 2
                && issue.message.contains("единственного"))
    );
    assert_eq!(picker_confirm(&mut app, 1, review.confirmation).len(), 1);
    assert_eq!(
        storage.download_jobs().unwrap()[0].source,
        torrent_with_id(ambiguous_pack, 0)
    );
    app.finish();
}

fn torrent_with_id(source: StoredSource, file_id: usize) -> StoredSource {
    let StoredSource::TorrentFile { path, .. } = source else {
        unreachable!()
    };
    StoredSource::TorrentFile {
        path,
        file_id: Some(file_id),
    }
}

#[test]
fn source_picker_independent_choices_ignore_superseded_handles_and_confirmations() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let series = media(213, MediaKind::Series);
    let first = write_picker_torrent(root.path(), "first.torrent", &["Show.S01E01.mkv"]);
    let second = write_picker_torrent(root.path(), "second.torrent", &["Show.S01E02.mp4"]);
    let mut app = picker_app(&paths, true);
    open_picker_card(&mut app, &series, &[(1, 0), (2, 0)]);
    let mut storage = Storage::open_default(&paths).unwrap();
    bind_picker_source(&mut storage, &series, Some(1), &first);
    bind_picker_source(&mut storage, &series, Some(2), &second);
    let selection = DownloadSelection::Episodes(vec![
        LibraryEpisode {
            season: 1,
            number: 2,
        },
        LibraryEpisode {
            season: 1,
            number: 1,
        },
        LibraryEpisode {
            season: 1,
            number: 2,
        },
    ]);
    let (old_options, options) = picker_options(&mut app, 1, &series, selection.clone());
    let old_handle = options.targets[0].sources[0].index;
    let (old_review, review) = picker_review(&mut app, 1, vec![old_handle]);
    let AsyncState::Ready(old) = review else {
        panic!("old review missing")
    };

    let (current_options, options) = picker_options(&mut app, 2, &series, selection);
    assert!(!old_options.is_current());
    assert!(!old_review.is_current());
    assert!(current_options.is_current());
    assert_eq!(options.targets.len(), 2);
    assert!(options.common.is_empty());
    assert!(matches!(
        picker_review(&mut app, 2, vec![old_handle]).1,
        AsyncState::Error(_)
    ));
    app.command(Command::CancelDownloadSources { request: 1 });
    assert!(current_options.is_current());

    let choices = options
        .targets
        .iter()
        .map(|target| target.sources[0].index)
        .collect();
    let (_, review) = picker_review(&mut app, 2, choices);
    let AsyncState::Ready(review) = review else {
        panic!("new review missing")
    };
    assert_ne!(review.confirmation, old.confirmation);
    app.command(Command::ConfirmDownload {
        request: 1,
        confirmation: old.confirmation,
    });
    app.command(Command::ConfirmDownload {
        request: 2,
        confirmation: old.confirmation,
    });
    let ids = picker_confirm(&mut app, 2, review.confirmation);
    let jobs = storage.download_jobs().unwrap();
    assert_eq!(ids.len(), 2);
    assert_eq!(jobs[0].source, torrent_with_id(second, 0));
    assert_eq!(jobs[1].source, torrent_with_id(first, 0));
    app.finish();
}

#[test]
fn source_picker_requires_fresh_confirmation_if_a_copy_appears_during_review() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let original = HttpOrigin::new(vec![2; 8192], HttpBehavior::Stable);
    let replacement = HttpOrigin::new(vec![8; 8192], HttpBehavior::FailFirstRange);
    let movie = media(214, MediaKind::Movie);
    let mut app = picker_app(&paths, false);
    open_picker_card(&mut app, &movie, &[]);
    let mut storage = Storage::open_default(&paths).unwrap();
    bind_picker_source(
        &mut storage,
        &movie,
        None,
        &StoredSource::Link(format!("http://{}/replacement.mp4", replacement.address)),
    );
    let (_, options) = picker_options(&mut app, 1, &movie, DownloadSelection::Film);
    let (_, review) = picker_review(&mut app, 1, vec![options.targets[0].sources[0].index]);
    let AsyncState::Ready(review) = review else {
        panic!("initial review missing")
    };
    assert!(review.replacements.is_empty());

    enqueue(&mut app, &movie, &original, None);
    item(&mut app, &movie, |item| item.state == DownloadState::Ready);
    let original_copy = copy(&storage, &movie, None);
    app.command(Command::ConfirmDownload {
        request: 1,
        confirmation: review.confirmation,
    });
    let Event::DownloadSourceReview {
        state: AsyncState::Ready(revised),
        ..
    } = app.wait("updated replacement confirmation", |event| {
        matches!(
            event,
            Event::DownloadSourceReview {
                request: 1,
                state: AsyncState::Ready(_),
                ..
            }
        )
    })
    else {
        unreachable!()
    };
    assert_ne!(revised.confirmation, review.confirmation);
    assert_eq!(revised.replacements, vec![None]);
    assert!(storage.download_jobs().unwrap().is_empty());
    assert_eq!(picker_confirm(&mut app, 1, revised.confirmation).len(), 1);
    item(&mut app, &movie, |item| {
        matches!(item.state, DownloadState::Failed(_))
    });
    assert_eq!(copy(&storage, &movie, None).id, original_copy.id);
    assert_eq!(fs::read(original_copy.path).unwrap(), vec![2; 8192]);
    app.finish();
}

#[test]
fn imported_torrent_can_download_without_a_player_then_reopen_from_collection() {
    use kadr_torrent::engine::{EngineOptions, RateLimit as TorrentRate};

    let workspace = tempfile::tempdir().unwrap();
    let paths = paths(workspace.path());
    let filename = "Owned.S01E02.mp4";
    let bytes = vec![45; 97_777];
    let metadata = metainfo(&[(filename, bytes.clone())], true);
    let seed_root = workspace.path().join("seed");
    fs::create_dir_all(&seed_root).unwrap();
    fs::write(seed_root.join(filename), &bytes).unwrap();
    let seed = LocalSeed::start(&seed_root, metadata.clone());
    let torrent_path = workspace.path().join("owned.torrent");
    fs::write(&torrent_path, metadata).unwrap();

    let options = EngineOptions {
        network_enabled: true,
        discovery_enabled: false,
        initial_peers: vec![seed.address()],
        download_limit: TorrentRate::Unlimited,
        upload_limit: TorrentRate::Paused,
        peer_limit: 1,
    };
    let (backend, events) =
        Engine::start_with_network(Some(paths.clone()), true, Some(options)).unwrap();
    let mut app = App { backend, events };
    app.ready();
    app.command(Command::PatchSettings {
        request: 21,
        patch: SettingsPatch::TorrentsEnabled(true),
    });
    app.wait("BitTorrent consent for owned peer", |event| matches!(event, Event::SettingsResult(result) if result.request == 21 && result.result.is_ok()));
    app.command(Command::ImportSource(
        ManualSource::torrent_file(torrent_path).unwrap(),
    ));
    app.wait("imported video selected", |event| {
        matches!(
            event,
            Event::SourceSelected {
                manual_torrent: true,
                playable: true,
                ..
            }
        )
    });
    let storage = Storage::open_default(&paths).unwrap();
    assert!(storage.collection(10).unwrap().is_empty());

    app.command(Command::DownloadImportedTorrent);
    let collection = app.wait(
        "completed torrent in collection",
        |event| matches!(event, Event::Collection(items) if items.len() == 1 && !items[0].added),
    );
    let Event::Collection(items) = collection else {
        unreachable!()
    };
    assert_eq!(items[0].item.title, filename);
    let id = items[0].item.id.clone();
    app.command(Command::AddImportedTorrent(" Моё видео ".into()));
    app.wait("added torrent shares the ready copy row", |event| {
        matches!(event, Event::Collection(items) if items.len() == 1 && items[0].added && items[0].item.title == "Моё видео")
    });
    app.command(Command::AddImportedTorrent("Новое название".into()));
    app.wait("repeat addition updates title", |event| {
        matches!(event, Event::Collection(items) if items.len() == 1 && items[0].item.title == "Новое название")
    });
    let ready = storage.download_copies().unwrap().pop().unwrap();
    assert_eq!(fs::read(&ready.path).unwrap(), bytes);
    app.command(Command::ClearHistory);
    app.wait(
        "clear history preserves added torrent",
        |event| matches!(event, Event::Collection(items) if items.len() == 1 && items[0].added),
    );
    app.finish();

    let mut app = App::start(&paths);
    app.ready();
    app.command(Command::OpenCollection(id));
    app.wait("reopened collection uses local copy", |event| {
        matches!(
            event,
            Event::SourceSelected {
                kind: None,
                playable: true,
                ..
            }
        )
    });
    app.finish();
}

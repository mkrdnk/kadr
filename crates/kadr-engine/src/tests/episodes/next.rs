use super::*;
use kadr_torrent::engine::{EngineOptions, PreparedTorrent, RateLimit as TorrentRate};

fn configure(paths: &AppPaths, quota: u64, prefetch: bool) {
    use kadr_storage::{SettingsFile, SettingsPatch as Patch};
    let mut storage = Storage::open_default(paths).unwrap();
    SettingsFile::new(paths)
        .patch_many(
            &mut storage,
            &[
                Patch::TorrentsEnabled(true),
                Patch::DefaultPlayer(kadr_storage::PlayerChoice::Explicit(
                    kadr_storage::PlayerPreference::Mpv,
                )),
                Patch::CatalogEnabled(false),
                Patch::PrefetchNextEpisode(prefetch),
                Patch::CacheLimit(kadr_storage::CacheLimit::Fixed(quota)),
                Patch::Download(kadr_storage::RateLimit::BytesPerSecond(1024 * 1024)),
                Patch::Upload(kadr_storage::RateLimit::Paused),
                Patch::MaxConnections(1),
            ],
        )
        .unwrap();
}

fn prepare_episode_order(paths: &AppPaths, path: &Path) -> (PlaybackTarget, PlaybackTarget) {
    let current = bind_episode(
        paths,
        &StoredSource::TorrentFile {
            path: path.to_owned(),
            file_id: Some(0),
        },
    );
    let next = PlaybackTarget {
        media_id: current.media_id.clone(),
        episode: Some(EpisodeKey::new(2, 1).unwrap()),
    };
    let mut storage = Storage::open_default(paths).unwrap();
    let record = storage.media_record(&current.media_id).unwrap().unwrap();
    storage
        .upsert_media_with_episodes(
            &record,
            &[
                current.episode.unwrap(),
                next.episode.unwrap(),
                EpisodeKey::new(2, 2).unwrap(),
            ],
        )
        .unwrap();
    (current, next)
}

fn seed(root: &Path, files: &[(&str, Vec<u8>)], descriptor: &Path) -> LocalSeed {
    let bytes = metainfo(files, true);
    let output = root.join("owned-series");
    fs::create_dir_all(&output).unwrap();
    for (name, bytes) in files {
        fs::write(output.join(name), bytes).unwrap();
    }
    fs::write(descriptor, &bytes).unwrap();
    LocalSeed::start(root, bytes)
}

fn watch(paths: &AppPaths, target: &PlaybackTarget, peers: Vec<SocketAddr>) -> App {
    let (backend, events) = Engine::start_with_network(
        Some(paths.clone()),
        true,
        Some(EngineOptions {
            network_enabled: true,
            discovery_enabled: false,
            initial_peers: peers,
            download_limit: TorrentRate::Bps(1024 * 1024),
            upload_limit: TorrentRate::Paused,
            peer_limit: 1,
        }),
    )
    .unwrap();
    let mut app = App { backend, events };
    app.ready();
    app.command(Command::OpenLibrary(library_id(target)));
    app.selected();
    app.command(Command::Play { resume: false });
    app.wait("mpv opened on selected file", |event| {
        matches!(event, Event::PlaybackActive(true))
    });
    app
}

fn next_state(app: &mut App, target: &PlaybackTarget, expected: NextEpisodeState) {
    let id = library_id(target);
    app.wait_for(Duration::from_secs(12), "next episode state", |event| {
        if let Event::NextEpisode(Some(episode)) = event {
            assert_eq!(
                episode.id, id,
                "the offer must not skip the next known episode"
            );
            return episode.state == expected;
        }
        false
    });
}

#[cfg(unix)]
#[test]
#[ignore = "requires ffmpeg/mpv and a loopback seed; cache ranges, EOF, exact cross-season handoff"]
fn real_next_episode_keeps_one_swarm_and_waits_for_explicit_post_eof_click() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let video = generate_video(&root.path().join("clip.mp4"));
    let torrent = root.path().join("season.torrent");
    let source = seed(
        &root.path().join("seed"),
        &[
            ("Own.S01E01.mp4", video.clone()),
            ("Own.S02E01.mp4", video.clone()),
            ("spare.bin", vec![7; 3 * 1024 * 1024]),
        ],
        &torrent,
    );
    let prepared = PreparedTorrent::from_bytes(fs::read(&torrent).unwrap().into()).unwrap();
    let quota = 2 * 1024 * 1024;
    assert!(prepared.total_bytes > quota);
    configure(&paths, quota, true);
    let (current, next) = prepare_episode_order(&paths, &torrent);
    let mut app = watch(&paths, &current, vec![source.address()]);
    let storage = Storage::open_default(&paths).unwrap();
    next_state(&mut app, &next, NextEpisodeState::Preparing);
    next_state(&mut app, &next, NextEpisodeState::Ready);
    app.wait("one selected range entry within quota", |event| {
        matches!(
            event, Event::CacheUsage(usage) if usage.active_entries == 1
                && usage.active_leases == 1 && usage.reserved_bytes <= quota
                && usage.reserved_bytes >= 2 * video.len() as u64
        )
    });
    assert!(storage.load_progress(&next).unwrap().is_none());
    fs::remove_file(torrent).unwrap();
    drop(source);
    seek_owned_mpv(f64::from(VIDEO_SECONDS) - 0.5);
    app.wait("genuine EOF closes the mpv session", |event| {
        matches!(event, Event::PlaybackActive(false))
    });
    assert!(storage.load_progress(&current).unwrap().unwrap().completed);
    assert!(storage.load_progress(&next).unwrap().is_none());
    app.command(Command::PatchSettings {
        request: 42,
        patch: SettingsPatch::DefaultPlayer(PlayerChoice::Explicit(PlayerPreference::Kadr)),
    });
    app.wait("the global default changes before the handoff", |event| {
        matches!(event, Event::SettingsResult(result) if result.request == 42 && result.result.is_ok())
    });
    let id = library_id(&next);
    app.command(Command::PlayNextEpisode(id.clone()));
    app.command(Command::PlayNextEpisode(id.clone()));
    app.wait("acceptance precedes clearing the offer", |event| {
        assert!(!matches!(event, Event::NextEpisode(None)));
        matches!(event, Event::NextEpisodeTransition { id: accepted_id, accepted: true } if *accepted_id == id)
    });
    app.wait(
        "starts the known next episode from retained verified bytes",
        |event| matches!(event, Event::PlaybackActive(true)),
    );
    app.wait("a repeated request is rejected after the handoff", |event| {
        assert!(!matches!(event, Event::PlaybackActive(false)));
        matches!(event, Event::NextEpisodeTransition { id: rejected_id, accepted: false } if *rejected_id == id)
    });
    assert_eq!(measured(&storage, &next, 1.0).origin, ProgressOrigin::Mpv);
    app.stopped();
    app.wait("no remaining background reservation", |event| {
        matches!(
            event, Event::CacheUsage(usage) if usage.active_leases == 0 && usage.reserved_bytes > 0
        )
    });
    app.finish();
}

#[test]
#[ignore = "requires ffmpeg/mpv and loopback seeds; saved exact source, promoted cross-hash buffer and Stop"]
fn real_next_episode_promotes_the_saved_source_without_skipping_or_reopening() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let video = generate_video(&root.path().join("clip.mp4"));
    let torrent = root.path().join("current.torrent");
    let current_seed = seed(
        &root.path().join("first-seed"),
        &[
            ("Own.S01E01.mp4", video.clone()),
            ("Own.S02E02.mp4", video.clone()),
        ],
        &torrent,
    );
    let next_descriptor = root.path().join("next.torrent");
    let next_seed = seed(
        &root.path().join("second-seed"),
        &[
            ("Own.S02E01.mp4", video),
            ("README.txt", b"fixture".to_vec()),
        ],
        &next_descriptor,
    );
    configure(&paths, 2 * 1024 * 1024, true);
    let (current, next) = prepare_episode_order(&paths, &torrent);
    let mut storage = Storage::open_default(&paths).unwrap();
    let descriptor = StoredSource::TorrentFile {
        path: next_descriptor.clone(),
        file_id: Some(0),
    };
    let source_id = descriptor.source_id().unwrap();
    storage.save_source(&source_id, &descriptor).unwrap();
    storage.link_source(&next, &source_id).unwrap();
    let mut app = watch(
        &paths,
        &current,
        vec![current_seed.address(), next_seed.address()],
    );
    next_state(&mut app, &next, NextEpisodeState::Ready);
    app.wait("independent lease retained until explicit promotion", |event| matches!(
        event, Event::CacheUsage(usage) if usage.active_entries == 2 && usage.active_leases == 2
    ));
    fs::remove_file(next_descriptor).unwrap();
    drop(next_seed);
    app.command(Command::PlayNextEpisode(library_id(&next)));
    app.wait("promoted saved source plays", |event| {
        matches!(event, Event::PlaybackActive(true))
    });
    assert!(!storage.load_progress(&current).unwrap().unwrap().completed);
    assert_eq!(measured(&storage, &next, 1.0).source_id, source_id);
    app.stopped();
    app.wait("manual Stop releases both leases", |event| {
        matches!(
            event, Event::CacheUsage(usage) if usage.active_entries == 0 && usage.active_leases == 0
        )
    });
    app.finish();
}

#[test]
#[ignore = "requires ffmpeg/mpv and a loopback seed; opt-out, no exact source and quota fallback"]
fn real_next_episode_falls_back_when_disabled_missing_or_out_of_space() {
    for (prefetch, include_next) in [(false, true), (true, false), (true, true)] {
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path());
        let video = generate_video(&root.path().join("clip.mp4"));
        assert!(video.len() < 1024 * 1024 - 16 * 1024);
        let torrent = root.path().join("current.torrent");
        let later_name = if include_next {
            "Own.S02E01.mp4"
        } else {
            "Own.S02E02.mp4"
        };
        let source = seed(
            &root.path().join("seed"),
            &[
                ("Own.S01E01.mp4", video),
                (later_name, vec![8; 2 * 1024 * 1024]),
            ],
            &torrent,
        );
        configure(&paths, 1024 * 1024, prefetch);
        let (current, next) = prepare_episode_order(&paths, &torrent);
        let mut app = watch(&paths, &current, vec![source.address()]);
        next_state(&mut app, &next, NextEpisodeState::Available);
        if prefetch {
            next_state(&mut app, &next, NextEpisodeState::Preparing);
            next_state(&mut app, &next, NextEpisodeState::Available);
        }
        app.command(Command::PlayNextEpisode(library_id(&next)));
        app.wait("normal source picker opens for the exact next episode", |event| {
            assert!(!matches!(event, Event::NextEpisode(Some(offer)) if offer.state == NextEpisodeState::Ready));
            matches!(event, Event::MediaSelected { episode: Some((2, 1)), .. })
        });
        app.wait(
            "no source is automatically started when speculative work is unavailable",
            |event| {
                matches!(
                    event,
                    Event::LibraryOpened {
                        source_available: false
                    }
                )
            },
        );
        app.finish();
    }
}

#[tokio::test]
async fn selected_stream_rechecks_legacy_payload_and_retains_unselected_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let video = vec![3; 60 * 1024];
    let other = vec![9; 100 * 1024];
    let prepared = PreparedTorrent::from_bytes(
        metainfo(
            &[
                ("Own.S01E01.mp4", video.clone()),
                ("later.mkv", other.clone()),
            ],
            true,
        )
        .into(),
    )
    .unwrap();
    let cache = kadr_cache::CacheManager::open(dir.path().join("cache"), 1024 * 1024).unwrap();
    let legacy = cache
        .reserve(prepared.validated_info_hash(), prepared.total_bytes)
        .unwrap();
    let payload = legacy.path().join("payload");
    fs::create_dir(&payload).unwrap();
    let mut damaged = video.clone();
    damaged[0] = 4;
    fs::write(payload.join("Own.S01E01.mp4"), &damaged).unwrap();
    fs::write(payload.join("later.mkv"), &other).unwrap();
    drop(legacy);

    let options = EngineOptions {
        network_enabled: true,
        discovery_enabled: false,
        download_limit: TorrentRate::Paused,
        ..EngineOptions::default()
    };
    let mut stream = crate::playback::Stream::torrent(
        Language::Russian,
        &prepared,
        0,
        &cache,
        options.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(!stream.torrent.as_ref().unwrap().selected_file_ready());
    stream.stop().await;
    drop(stream);
    assert_eq!(fs::read(payload.join("Own.S01E01.mp4")).unwrap(), damaged);
    assert_eq!(fs::read(payload.join("later.mkv")).unwrap(), other);
    fs::write(payload.join("Own.S01E01.mp4"), &video).unwrap();

    let mut stream = crate::playback::Stream::torrent(
        Language::Russian,
        &prepared,
        0,
        &cache,
        options,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(stream.torrent.as_ref().unwrap().selected_file_ready());
    stream.stop().await;
    drop(stream);
    assert_eq!(fs::read(payload.join("later.mkv")).unwrap(), other);
    assert_eq!(cache.usage().unwrap().active_leases, 0);
}

#[test]
#[ignore = "requires ffmpeg/mpv; explicit Stop cancels a buffer waiting for loopback peers"]
fn real_next_episode_stop_during_preparation_keeps_progress_and_partial_cache() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let video = generate_video(&root.path().join("clip.mp4"));
    let torrent = root.path().join("current.torrent");
    let next_video = vec![6; 900 * 1024];
    let descriptor = metainfo(
        &[
            ("Own.S01E01.mp4", video.clone()),
            ("Own.S02E01.mp4", next_video.clone()),
        ],
        true,
    );
    let prepared = PreparedTorrent::from_bytes(descriptor.clone().into()).unwrap();
    fs::write(&torrent, descriptor).unwrap();
    let quota = 2 * 1024 * 1024;
    configure(&paths, quota, true);
    let (current, next) = prepare_episode_order(&paths, &torrent);
    let cache =
        kadr_cache::CacheManager::open(paths.cache_dir().join("torrents-v1"), quota).unwrap();
    let legacy = cache
        .reserve(prepared.validated_info_hash(), prepared.total_bytes)
        .unwrap();
    let payload = legacy.path().join("payload");
    fs::create_dir(&payload).unwrap();
    fs::write(payload.join("Own.S01E01.mp4"), video).unwrap();
    let next_path = payload.join("Own.S02E01.mp4");
    let partly_cached = &next_video[..64 * 1024];
    fs::write(&next_path, partly_cached).unwrap();
    drop(legacy);
    drop(cache);

    let mut app = watch(&paths, &current, Vec::new());
    next_state(&mut app, &next, NextEpisodeState::Preparing);
    let destination = root.path().join("permanent.mp4");
    app.command(Command::SaveTo(destination.clone()));
    next_state(&mut app, &next, NextEpisodeState::Available);
    let storage = Storage::open_default(&paths).unwrap();
    eventually(
        WAIT,
        "manual save finishes after cancelling preparation",
        || {
            storage
                .saved_file(&current)
                .unwrap()
                .is_some_and(|saved| saved.path == destination && saved.path.is_file())
        },
    );
    app.command(Command::OpenIn(PlayerPreference::Mpv));
    next_state(&mut app, &next, NextEpisodeState::Preparing);
    app.command(Command::Stop);
    app.wait("explicit stop cleared pending next action", |event| {
        matches!(event, Event::NextEpisode(None))
    });
    app.wait("cancellation joined and released the lease", |event| {
        matches!(
            event, Event::CacheUsage(usage) if usage.active_leases == 0
        )
    });
    let current_progress = storage.load_progress(&current).unwrap().unwrap();
    assert!(!current_progress.completed);
    assert!(storage.load_progress(&next).unwrap().is_none());
    assert_eq!(
        &fs::read(next_path).unwrap()[..partly_cached.len()],
        partly_cached
    );
    let id = library_id(&next);
    app.command(Command::PlayNextEpisode(id.clone()));
    app.wait("explicit Stop invalidates the episode action", |event| {
        assert!(!matches!(event, Event::PlaybackActive(true)));
        matches!(event, Event::NextEpisodeTransition { id: rejected_id, accepted: false } if *rejected_id == id)
    });
    app.command(Command::ClearCache);
    app.wait(
        "cache remains operable after ignored stale action",
        |event| {
            assert!(!matches!(event, Event::PlaybackActive(true)));
            matches!(event, Event::CacheUsage(usage) if usage.reserved_bytes == 0)
        },
    );
    app.finish();
}

#[test]
fn startup_reservation_reuses_shared_ranges_without_recharging_them() {
    let root = tempfile::tempdir().unwrap();
    let cache = kadr_cache::CacheManager::open(root.path().join("cache"), 1024 * 1024).unwrap();
    let prepared = PreparedTorrent::from_bytes(
        metainfo(
            &[
                ("Current.mp4", vec![1; 12_001]),
                ("Next.mp4", vec![2; 40_023]),
                ("Unselected.mp4", vec![3; 96_000]),
            ],
            true,
        )
        .into(),
    )
    .unwrap();
    let selected = prepared.selected_file_coverage(0).unwrap();
    let startup = prepared.startup_coverage(1).unwrap();
    assert!(startup.torrent_range.start < selected.torrent_range.end);
    let key = prepared.validated_info_hash();
    let current = cache
        .reserve_files(key, &crate::playback::cache_coverage(selected))
        .unwrap();
    let before = cache.usage().unwrap();
    assert_eq!(before.reserved_bytes, 16 * 1024);
    let next = crate::playback::cache_coverage(startup.clone());
    drop(cache.try_reserve_files(key, &next).unwrap());
    let after = cache.usage().unwrap();
    assert_eq!(after.reserved_bytes, startup.torrent_range.end);
    assert!(after.outstanding_bytes >= after.reserved_bytes);
    drop(cache.try_reserve_files(key, &next).unwrap());
    let reused = cache.usage().unwrap();
    assert_eq!(reused.reserved_bytes, after.reserved_bytes);
    assert_eq!(reused.outstanding_bytes, after.outstanding_bytes);
    assert_eq!(reused.active_leases, 1);
    drop(current);
}

#[test]
#[ignore = "requires FFmpeg, libmpv via KADR_LIBMPV and loopback BitTorrent"]
fn real_embedded_torrent_subtitles_and_live_next_episode() {
    let root = tempfile::tempdir().unwrap();
    let paths = paths(root.path());
    let video = generate_video(&root.path().join("clip.mp4"));
    let torrent = root.path().join("embedded.torrent");
    let source = seed(
        &root.path().join("seed"),
        &[
            ("Own.S01E01.mp4", video.clone()),
            ("Own.S02E01.mp4", video),
            (
                "Own.S01E01.en.srt",
                b"1\n00:00:00,000 --> 00:00:15,000\nKadr test\n".to_vec(),
            ),
        ],
        &torrent,
    );
    configure(&paths, 8 * 1024 * 1024, true);
    let (current, next) = prepare_episode_order(&paths, &torrent);
    let (backend, events) = Engine::start_with_network(
        Some(paths.clone()),
        true,
        Some(EngineOptions {
            network_enabled: true,
            discovery_enabled: false,
            initial_peers: vec![source.address()],
            download_limit: TorrentRate::Bps(1024 * 1024),
            upload_limit: TorrentRate::Paused,
            peer_limit: 1,
        }),
    )
    .unwrap();
    let mut app = App { backend, events };
    app.ready();
    app.command(Command::OpenLibrary(library_id(&current)));
    app.selected();
    app.command(Command::LaunchPlayback {
        input: crate::PlaybackInput::Prepared,
        player: PlayerPreference::Kadr,
        overrides: PlaybackOverrides::default(),
        resume: false,
    });
    let Event::EmbeddedOpened(opened) = app.wait("embedded player opened", |event| {
        matches!(event, Event::EmbeddedOpened(_))
    }) else {
        unreachable!()
    };
    assert_eq!(opened.subtitles.len(), 1);
    let session = opened.id;
    opened.surface.set_visible(false);
    app.command(Command::EmbeddedSubtitle {
        id: session,
        file: opened.subtitles[0].id,
    });
    app.wait_for(
        Duration::from_secs(12),
        "verified torrent subtitle selected",
        |event| {
            matches!(event, Event::EmbeddedUpdated { id, state, .. } if *id == session
            && state.tracks.iter().any(|track| track.subtitle && track.selected))
        },
    );

    let id = library_id(&next);
    let storage = Storage::open_default(&paths).unwrap();
    next_state(&mut app, &next, NextEpisodeState::Ready);
    app.command(Command::PlayNextEpisode(id.clone()));
    app.wait("live next accepted", |event| {
        matches!(event, Event::NextEpisodeTransition { id: found, accepted: true } if found == &id)
    });
    let Event::EmbeddedOpened(opened) = app.wait("the next episode also uses Kadr", |event| {
        matches!(event, Event::EmbeddedOpened(_))
    }) else {
        unreachable!()
    };
    assert_ne!(opened.id, session);
    assert!(
        opened
            .subtitles
            .iter()
            .all(|subtitle| subtitle.name.ends_with(".srt"))
    );
    let last = storage.load_progress(&current).unwrap().unwrap();
    assert_eq!(last.origin, ProgressOrigin::Kadr);
    assert!(last.position_seconds > 0. && !last.completed);
    app.command(Command::EmbeddedControl {
        id: session,
        control: EmbeddedControl::TogglePause,
    });
    app.wait("the stale pause did not affect the new session", |event| {
        matches!(event, Event::EmbeddedUpdated { id, state, .. } if *id == opened.id && !state.paused
            && state.position.is_some_and(|position| position > 0.5))
    });
    app.stopped();
}

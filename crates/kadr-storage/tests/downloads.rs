mod common;

use std::{fs, path::Path};

use kadr_core::catalog::{Episode, Media, MediaKind};
use kadr_storage::{
    AppPaths, DownloadCleanupKind, DownloadFailure, DownloadId, DownloadLocation, DownloadProgress,
    DownloadStatus, EpisodeKey, Error, MediaId, NewDownload, PlaybackProgress, PlaybackTarget,
    ProgressOrigin, SCHEMA_VERSION, SavedFile, SettingsFile, SettingsPatch, SettingsSection,
    Storage, StoredSource,
};
use rusqlite::Connection;

const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

fn movie(id: u64) -> Media {
    Media {
        id: format!("trakt:movie:{id}"),
        title: format!("Film {id}"),
        original_title: Some("Original title".into()),
        year: Some(2001),
        external: Default::default(),
        aired_episodes: None,
        rating_tenths: Some(83),
        runtime_minutes: Some(90),
        genres: vec!["drama".into()],
        certification: Some("PG-13".into()),
        external_ratings: Vec::new(),
        description: "Trakt overview".into(),
        poster_url: Some("https://media.trakt.tv/movies/42/original/poster.jpg".into()),
        backdrop_url: Some("https://media.trakt.tv/movies/42/original/fanart.jpg".into()),
        kind: MediaKind::Movie,
        episodes: Vec::new(),
        attribution: "Metadata provided by Trakt.".into(),
        license: None,
        source_page: format!("https://trakt.tv/movies/{id}"),
    }
}

fn series(id: u64, episodes: &[u16]) -> Media {
    Media {
        id: format!("trakt:show:{id}"),
        kind: MediaKind::Series,
        episodes: episodes
            .iter()
            .map(|&number| Episode {
                season: 1,
                number,
                title: format!("Episode {number}"),
                description: format!("Overview for episode {number}"),
                runtime_minutes: Some(30),
                screenshot_url: None,
            })
            .collect(),
        source_page: format!("https://trakt.tv/shows/{id}"),
        ..movie(id)
    }
}

fn job(root: &Path, media: &Media, episode: Option<u16>, name: &str) -> NewDownload {
    NewDownload {
        target: PlaybackTarget {
            media_id: MediaId::new(media.id.as_str()).unwrap(),
            episode: episode.map(|number| EpisodeKey::new(1, number).unwrap()),
        },
        source: StoredSource::Link("https://video.example/clip.mp4".into()),
        location: DownloadLocation {
            root: root.into(),
            work_dir: root.join(format!(".{name}.work")),
            output_path: root.join(format!("{name}.mp4")),
        },
        quality: Some("1080p".into()),
        language: Some("ru".into()),
    }
}

#[test]
fn fifo_manual_pause_and_source_selection_survive_a_cold_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let location = dir.path().join("removable");
    let media = series(42, &[1, 2]);
    let mut second_episode = job(&location, &media, Some(2), "second");
    let mut first_episode = job(&location, &media, Some(1), "first");
    second_episode.source = StoredSource::RuTracker {
        topic_id: 234,
        info_hash: HASH.into(),
        file_id: Some(8),
    };
    first_episode.source = StoredSource::TorrentFile {
        path: dir.path().join("selected.torrent"),
        file_id: Some(3),
    };
    let mut storage = Storage::open(&db).unwrap();
    let ids = storage
        .enqueue_downloads(&media, &[second_episode.clone(), first_episode.clone()])
        .unwrap();
    let progress = DownloadProgress {
        verified_bytes: 4096,
        total_bytes: Some(8000),
    };
    assert!(storage.save_download_progress(ids[0], progress).unwrap());
    assert!(
        storage
            .set_download_status(ids[0], DownloadStatus::Paused)
            .unwrap()
    );
    assert!(
        storage
            .set_download_status(ids[1], DownloadStatus::Failed(DownloadFailure::Network))
            .unwrap()
    );
    assert!(!location.exists());
    drop(storage);

    let mut storage = Storage::open(&db).unwrap();
    let jobs = storage.download_jobs().unwrap();
    assert_eq!(jobs.iter().map(|job| job.id).collect::<Vec<_>>(), ids);
    assert_eq!(jobs[0].status, DownloadStatus::Paused);
    assert_eq!(jobs[0].progress, progress);
    assert_eq!(jobs[0].target, second_episode.target);
    assert_eq!(jobs[0].location, second_episode.location);
    assert_eq!(
        jobs[0].source_id,
        second_episode.source.source_id().unwrap()
    );
    assert_eq!(jobs[0].source, second_episode.source);
    assert_eq!(jobs[0].quality.as_deref(), Some("1080p"));
    assert_eq!(jobs[0].language.as_deref(), Some("ru"));
    assert_eq!(
        jobs[1].status,
        DownloadStatus::Failed(DownloadFailure::Network)
    );
    assert_eq!(jobs[1].source, first_episode.source);
    assert!(
        storage
            .set_download_status(ids[1], DownloadStatus::Queued)
            .unwrap()
    );
    assert_eq!(
        storage.download_job(ids[1]).unwrap().unwrap().status,
        DownloadStatus::Queued
    );
    assert!(storage.download_copies().unwrap().is_empty());
    assert_eq!(
        storage.download_media(&jobs[0].target.media_id).unwrap(),
        Some(media)
    );

    assert!(!storage.finish_download(ids[0], 8000, 100).unwrap());
    assert!(
        !storage
            .save_download_progress(ids[0], DownloadProgress::default())
            .unwrap()
    );
    assert!(
        storage
            .set_download_status(ids[0], DownloadStatus::Queued)
            .unwrap()
    );
    assert!(
        storage
            .save_download_progress(ids[0], DownloadProgress::default())
            .unwrap()
    );
    assert_eq!(
        storage.download_job(ids[0]).unwrap().unwrap().progress,
        DownloadProgress::default()
    );
}

#[test]
fn replacement_and_cleanup_are_atomic_and_legacy_exports_are_independent() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let root = dir.path().join("downloads");
    let media = movie(42);
    let initial = job(&root, &media, None, "initial");
    let replacement = job(&root, &media, None, "next");
    let later = job(&root, &media, None, "later");
    let source_id = initial.source.source_id().unwrap();
    let exported = SavedFile {
        target: initial.target.clone(),
        path: dir.path().join("legacy-exports").join("export.mp4"),
        saved_at: 20,
    };
    let progress = PlaybackProgress {
        target: initial.target.clone(),
        source_id: source_id.clone(),
        position_seconds: 24.0,
        duration_seconds: Some(72.0),
        updated_at: 10,
        completed: false,
        origin: ProgressOrigin::Mpv,
    };

    let mut storage = Storage::open(&db).unwrap();
    storage
        .record_opened_target(&initial.target, &source_id, 10)
        .unwrap();
    storage
        .save_progress_for_source(&progress, &initial.source)
        .unwrap();
    storage.save_saved_file(&exported).unwrap();
    let first = storage
        .enqueue_downloads(&media, std::slice::from_ref(&initial))
        .unwrap()[0];
    assert!(storage.finish_download(first, 8192, 100).unwrap());
    let original = storage.download_copy(&initial.target).unwrap().unwrap();
    assert_eq!(original.id, first);
    assert_eq!(original.path, initial.location.output_path);
    assert_eq!(original.bytes, 8192);
    assert_eq!(original.source_id, source_id);

    let canceled = storage.enqueue_downloads(&media, &[replacement]).unwrap()[0];
    assert_eq!(
        storage.download_copy(&initial.target).unwrap(),
        Some(original.clone())
    );
    assert!(storage.cancel_download(canceled).unwrap());
    assert!(!storage.cancel_download(first).unwrap());
    assert_eq!(
        storage.download_copy(&initial.target).unwrap(),
        Some(original.clone())
    );
    assert_eq!(
        storage.load_progress(&initial.target).unwrap(),
        Some(progress)
    );
    let cleanup = storage.download_cleanup().unwrap();
    assert_eq!(cleanup.len(), 3);
    assert!(!cleanup.iter().any(|entry| entry.path == original.path));

    let next = storage
        .enqueue_downloads(&media, std::slice::from_ref(&later))
        .unwrap()[0];
    assert!(first < canceled && canceled < next);
    storage.clear_playback_data().unwrap();
    assert_eq!(
        storage.saved_file(&initial.target).unwrap(),
        Some(exported.clone())
    );
    assert!(storage.load_progress(&initial.target).unwrap().is_none());
    assert!(storage.load_source(&source_id).unwrap().is_none());
    assert_eq!(
        storage.download_job(next).unwrap().unwrap().source,
        later.source
    );
    assert_eq!(
        storage.download_media(&initial.target.media_id).unwrap(),
        Some(media.clone())
    );

    let raw = Connection::open(&db).unwrap();
    raw.execute_batch(
        "CREATE TRIGGER interrupted_finish BEFORE UPDATE ON managed_downloads
         WHEN NEW.state = 'ready' BEGIN SELECT RAISE(ABORT, 'fixture interruption'); END;",
    )
    .unwrap();
    assert_eq!(
        storage.finish_download(next, 9000, 110),
        Err(Error::Database)
    );
    assert_eq!(
        storage.download_copy(&initial.target).unwrap(),
        Some(original.clone())
    );
    assert!(storage.download_job(next).unwrap().is_some());
    assert_eq!(storage.download_cleanup().unwrap(), cleanup);
    raw.execute_batch("DROP TRIGGER interrupted_finish;")
        .unwrap();
    drop(raw);

    assert!(storage.finish_download(next, 9000, 110).unwrap());
    assert!(!storage.finish_download(next, 9000, 110).unwrap());
    drop(storage);
    let mut storage = Storage::open(&db).unwrap();
    let copies = storage.download_copies().unwrap();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].id, next);
    assert_eq!(copies[0].path, later.location.output_path);
    assert!(storage.download_jobs().unwrap().is_empty());
    let cleanup = storage.download_cleanup().unwrap();
    assert!(cleanup.iter().any(|entry| entry.id == first
        && entry.kind == DownloadCleanupKind::OutputFile
        && entry.path == original.path));
    assert!(
        cleanup
            .iter()
            .any(|entry| entry.id == next && entry.kind == DownloadCleanupKind::WorkDirectory)
    );
    assert!(!cleanup.iter().any(|entry| entry.path == copies[0].path));
    assert!(
        storage
            .ack_download_cleanup(first, DownloadCleanupKind::OutputFile)
            .unwrap()
    );
    assert!(
        !storage
            .ack_download_cleanup(first, DownloadCleanupKind::OutputFile)
            .unwrap()
    );
    assert_eq!(
        storage.remove_download_copies(&[next, first]),
        Err(Error::DownloadChanged)
    );
    assert_eq!(storage.download_copies().unwrap(), copies);
    assert_eq!(
        storage.download_media(&initial.target.media_id).unwrap(),
        Some(media)
    );
    assert_eq!(
        storage.remove_download_copies(&[next]).unwrap(),
        vec![initial.target.media_id.clone()]
    );
    assert!(
        storage
            .download_media(&initial.target.media_id)
            .unwrap()
            .is_none()
    );
    assert_eq!(storage.saved_file(&initial.target).unwrap(), Some(exported));
}

#[test]
fn episode_snapshots_follow_managed_references_across_partial_catalog_updates() {
    let dir = tempfile::tempdir().unwrap();
    let mut storage = Storage::open(&dir.path().join("db")).unwrap();
    let first_media = series(42, &[1]);
    let first_job = job(dir.path(), &first_media, Some(1), "first");
    let first = storage
        .enqueue_downloads(&first_media, std::slice::from_ref(&first_job))
        .unwrap()[0];
    storage.finish_download(first, 8000, 100).unwrap();

    let next_media = series(42, &[2]);
    let second_job = job(dir.path(), &next_media, Some(2), "second");
    let second = storage
        .enqueue_downloads(&next_media, &[second_job])
        .unwrap()[0];
    let snapshot = storage
        .download_media(&first_job.target.media_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        snapshot.episodes,
        [
            first_media.episodes[0].clone(),
            next_media.episodes[0].clone()
        ]
    );
    assert!(storage.remove_download_copies(&[first]).unwrap().is_empty());
    assert_eq!(
        storage.download_media(&first_job.target.media_id).unwrap(),
        Some(snapshot)
    );
    assert!(storage.download_job(second).unwrap().is_some());
    assert!(storage.cancel_download(second).unwrap());
    assert!(
        storage
            .download_media(&first_job.target.media_id)
            .unwrap()
            .is_none()
    );
}

#[test]
fn enqueue_is_all_or_nothing_and_owned_paths_stay_reserved_until_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let mut storage = Storage::open(&dir.path().join("db")).unwrap();
    let media = series(42, &[1, 2]);
    let first = job(dir.path(), &media, Some(1), "first");
    let invalid = job(dir.path(), &media, Some(3), "absent");
    assert_eq!(
        storage.enqueue_downloads(&media, &[first.clone(), invalid]),
        Err(Error::InvalidInput("download target")),
    );
    let mut overlap = job(dir.path(), &media, Some(2), "second");
    overlap.location.output_path = first.location.work_dir.join("nested.mp4");
    assert_eq!(
        storage.enqueue_downloads(&media, &[first.clone(), overlap]),
        Err(Error::InvalidInput("overlapping download paths")),
    );
    assert!(storage.download_jobs().unwrap().is_empty());
    assert!(
        storage
            .download_media(&first.target.media_id)
            .unwrap()
            .is_none()
    );

    let id = storage
        .enqueue_downloads(&media, std::slice::from_ref(&first))
        .unwrap()[0];
    let duplicate = job(dir.path(), &media, Some(1), "duplicate");
    assert_eq!(
        storage.enqueue_downloads(&media, &[duplicate]),
        Err(Error::DownloadChanged)
    );
    assert_eq!(
        storage.save_download_progress(
            id,
            DownloadProgress {
                verified_bytes: 91,
                total_bytes: Some(90)
            }
        ),
        Err(Error::InvalidInput("download progress")),
    );
    storage.cancel_download(id).unwrap();
    assert_eq!(
        storage.enqueue_downloads(&media, std::slice::from_ref(&first)),
        Err(Error::InvalidInput("overlapping download paths")),
    );
    for entry in storage.download_cleanup().unwrap() {
        storage.ack_download_cleanup(entry.id, entry.kind).unwrap();
    }
    let next = storage.enqueue_downloads(&media, &[first]).unwrap()[0];
    assert!(next > id);
}

#[test]
fn only_safe_replay_fields_reach_the_database_or_debug_output() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let mut storage = Storage::open(&db).unwrap();
    let media = movie(42);
    let mut input = job(dir.path(), &media, None, "fixture");
    input.source =
        StoredSource::Link("https://private.example/video?passkey=fixture-secret".into());
    let error = storage
        .enqueue_downloads(&media, std::slice::from_ref(&input))
        .unwrap_err();
    assert_eq!(error, Error::InvalidInput("download URL"));
    assert!(!format!("{input:?} {error:?} {error}").contains("fixture-secret"));
    input.source = StoredSource::TorrentLink {
        uri: format!(
            "magnet:?xt=urn:btih:{HASH}&tr=http%3A%2F%2Fbt.t-ru.org%2Fann&tr=https%3A%2F%2Fprivate.example%2Ffixture-secret%2Fannounce&dn=fixture-secret&ws=https%3A%2F%2Fprivate.example%2Ffixture-secret"
        ),
        file_id: Some(11),
    };
    let source_id = input.source.source_id().unwrap();
    let id = storage.enqueue_downloads(&media, &[input]).unwrap()[0];
    let managed = storage.download_job(id).unwrap().unwrap();
    assert_eq!(managed.source_id, source_id);
    assert_eq!(managed.source.file_id(), Some(11));
    let StoredSource::TorrentLink { uri, .. } = managed.source else {
        panic!("expected magnet")
    };
    assert!(uri.contains("bt.t-ru.org"));
    assert!(!uri.contains("private.example"));
    assert!(!uri.contains("fixture-secret"));
    drop(storage);
    assert!(
        !fs::read(&db)
            .unwrap()
            .windows(b"fixture-secret".len())
            .any(|window| window == b"fixture-secret")
    );
}

fn drop_recent_app_state_columns(connection: &Connection) {
    connection
        .execute_batch(
            "ALTER TABLE app_state DROP COLUMN main_height;
         ALTER TABLE app_state DROP COLUMN main_width;
         ALTER TABLE app_state DROP COLUMN player_volume;
         ALTER TABLE app_state DROP COLUMN player_muted;
         ALTER TABLE app_state DROP COLUMN player_speed;
         ALTER TABLE app_state DROP COLUMN caption_scale;
         ALTER TABLE app_state DROP COLUMN player_scale;",
        )
        .unwrap();
}

#[test]
fn v15_library_and_settings_survive_and_new_paths_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_roots(
        dir.path().join("data"),
        dir.path().join("config"),
        dir.path().join("cache"),
    )
    .unwrap();
    assert_eq!(paths.downloads_dir(), paths.data_dir().join("downloads"));
    let file = SettingsFile::new(&paths);
    let mut storage = Storage::open_default(&paths).unwrap();
    fs::write(
        file.path(),
        "[appearance]\ntheme = 'dark'\n[custom]\nfield = true # keep\n",
    )
    .unwrap();
    let media = movie(42);
    let first = job(&paths.downloads_dir(), &media, None, "first");
    let source_id = first.source.source_id().unwrap();
    storage
        .record_opened_target(&first.target, &source_id, 10)
        .unwrap();
    let exported = SavedFile {
        target: first.target.clone(),
        path: dir.path().join("export.mp4"),
        saved_at: 20,
    };
    storage.save_saved_file(&exported).unwrap();
    drop(storage);

    let old = Connection::open(paths.database_path()).unwrap();
    common::drop_download_schema(&old);
    drop_recent_app_state_columns(&old);
    old.pragma_update(None, "user_version", 15).unwrap();
    drop(old);
    let mut storage = Storage::open_default(&paths).unwrap();
    let new = Connection::open(paths.database_path()).unwrap();
    let version: i64 = new
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert_eq!(
        storage.load_app_state().unwrap().embedded,
        kadr_storage::EmbeddedPreferences::default()
    );
    assert_eq!(
        storage
            .library_target(&first.target)
            .unwrap()
            .unwrap()
            .opened_at,
        Some(10)
    );
    assert_eq!(storage.saved_file(&first.target).unwrap(), Some(exported));
    assert_eq!(
        file.load_or_migrate(&mut storage)
            .unwrap()
            .downloads_directory,
        None
    );
    let id = storage
        .enqueue_downloads(&media, std::slice::from_ref(&first))
        .unwrap()[0];
    let new_directory = dir.path().join("other destination");
    let settings = file
        .patch(
            &mut storage,
            SettingsPatch::DownloadsDirectory(Some(new_directory.clone())),
        )
        .unwrap();
    assert_eq!(settings.downloads_directory.as_ref(), Some(&new_directory));
    let document = fs::read_to_string(file.path()).unwrap();
    assert!(document.contains("[downloads]"));
    assert!(document.contains("[custom]\nfield = true # keep"));
    drop(storage);

    let mut storage = Storage::open_default(&paths).unwrap();
    assert_eq!(file.load_or_migrate(&mut storage).unwrap(), settings);
    assert_eq!(
        storage.download_job(id).unwrap().unwrap().location.root,
        paths.downloads_dir()
    );
    assert_eq!(
        file.patch(
            &mut storage,
            SettingsPatch::DownloadsDirectory(Some("private-relative".into()))
        ),
        Err(Error::InvalidInput("downloads directory")),
    );
    assert_eq!(fs::read_to_string(file.path()).unwrap(), document);
    let reset = file
        .patch(
            &mut storage,
            SettingsPatch::ResetSection(SettingsSection::Cache),
        )
        .unwrap();
    assert_eq!(reset.downloads_directory, None);
    assert!(DownloadId::new(0).is_err());
}

#[test]
fn v16_collection_keeps_explicit_entries_and_ready_copies_separate_from_history() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let mut store = Storage::open(&db).unwrap();
    let series = series(321, &[1, 2]);
    let first = job(dir.path(), &series, Some(1), "one");
    let second = job(dir.path(), &series, Some(2), "two");
    let series_target = PlaybackTarget {
        media_id: first.target.media_id.clone(),
        episode: None,
    };
    let source_id = first.source.source_id().unwrap();
    store
        .record_opened_target(&second.target, &source_id, 10)
        .unwrap();
    store.set_favorite(&series_target.media_id, true).unwrap();
    let ids = store
        .enqueue_downloads(&series, &[first.clone(), second.clone()])
        .unwrap();
    store.finish_download(ids[0], 1024, 20).unwrap();
    let export = SavedFile {
        target: job(dir.path(), &movie(7), None, "export").target,
        path: dir.path().join("export.mp4"),
        saved_at: 21,
    };
    store.save_saved_file(&export).unwrap();
    drop(store);

    let raw = Connection::open(&db).unwrap();
    drop_recent_app_state_columns(&raw);
    raw.execute_batch(
        "DROP TABLE hidden_collection_copies; DROP TABLE added_torrents; PRAGMA user_version = 16;",
    )
    .unwrap();
    drop(raw);
    let mut store = Storage::open(&db).unwrap();
    let targets: Vec<_> = store
        .collection(10)
        .unwrap()
        .into_iter()
        .map(|entry| (entry.item.target, entry.added))
        .collect();
    assert_eq!(
        targets,
        [(export.target, false), (series_target.clone(), true)]
    );
    assert_eq!(
        store
            .library_target(&second.target)
            .unwrap()
            .unwrap()
            .opened_at,
        Some(10)
    );
    assert!(store.collection_target(&second.target).unwrap().is_none());

    store.set_favorite(&series_target.media_id, false).unwrap();
    assert!(
        !store
            .collection_target(&series_target)
            .unwrap()
            .unwrap()
            .added
    );
    assert!(store.collection_target(&first.target).unwrap().is_some());
    store.remove_download_copies(&ids[..1]).unwrap();
    assert!(store.collection_target(&first.target).unwrap().is_none());
    store.cancel_download(ids[1]).unwrap();
    assert_eq!(store.collection(10).unwrap().len(), 1);
}

#[test]
fn removing_collection_entries_keeps_playback_and_copies_independent() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let mut store = Storage::open(&db).unwrap();
    let series = series(322, &[1, 2]);
    let first = job(dir.path(), &series, Some(1), "one");
    let second = job(dir.path(), &series, Some(2), "two");
    let title = PlaybackTarget {
        media_id: first.target.media_id.clone(),
        episode: None,
    };
    store.set_favorite(&title.media_id, true).unwrap();
    let source_id = first.source.source_id().unwrap();
    store
        .record_opened_target(&first.target, &source_id, 10)
        .unwrap();
    let ids = store
        .enqueue_downloads(&series, &[first.clone(), second.clone()])
        .unwrap();
    for (&id, job) in ids.iter().zip([&first, &second]) {
        fs::write(&job.location.output_path, b"copy").unwrap();
        assert!(store.finish_download(id, 4, 20).unwrap());
    }
    let export = SavedFile {
        target: first.target.clone(),
        path: dir.path().join("export.mp4"),
        saved_at: 21,
    };
    fs::write(&export.path, b"export").unwrap();
    store.save_saved_file(&export).unwrap();

    let cards = store.collection(10).unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].item.target, title);
    assert!(cards[0].added);
    assert!(!store.remove_collection_target(&first.target).unwrap());
    assert!(store.collection_target(&first.target).unwrap().is_none());
    assert!(store.collection_target(&second.target).unwrap().is_some());
    assert!(store.collection_target(&title).unwrap().unwrap().added);
    assert_eq!(
        store
            .library_target(&first.target)
            .unwrap()
            .unwrap()
            .opened_at,
        Some(10)
    );
    assert!(store.remove_collection_target(&title).unwrap());
    assert!(store.collection(10).unwrap().is_empty());
    assert!(store.download_copy(&second.target).unwrap().is_some());
    assert!(
        !store
            .library_entry(&title.media_id)
            .unwrap()
            .unwrap()
            .favorite
    );
    assert!(store.collection_target(&title).unwrap().is_none());
    drop(store);

    let mut store = Storage::open(&db).unwrap();
    assert!(store.collection_target(&first.target).unwrap().is_none());
    assert_eq!(
        store.saved_file(&first.target).unwrap(),
        Some(export.clone())
    );
    assert_eq!(
        store.download_copy(&first.target).unwrap().unwrap().id,
        ids[0]
    );
    assert_eq!(fs::read(&first.location.output_path).unwrap(), b"copy");
    assert_eq!(fs::read(&export.path).unwrap(), b"export");

    let new_copy = job(dir.path(), &series, Some(1), "new");
    let new_job = store.enqueue_downloads(&series, &[new_copy]).unwrap()[0];
    assert!(store.collection_target(&first.target).unwrap().is_none());
    assert!(store.finish_download(new_job, 4, 30).unwrap());
    assert!(store.collection_target(&first.target).unwrap().is_some());

    store.remove_collection_target(&first.target).unwrap();
    store
        .save_saved_file(&SavedFile {
            saved_at: 31,
            ..export
        })
        .unwrap();
    assert!(store.collection_target(&first.target).unwrap().is_some());
}

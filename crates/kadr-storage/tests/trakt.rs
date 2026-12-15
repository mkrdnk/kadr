use kadr_storage::{
    trakt::{Changes, Entry},
    *,
};

fn movie() -> PlaybackTarget {
    PlaybackTarget {
        media_id: MediaId::new("trakt:movie:123").unwrap(),
        episode: None,
    }
}
fn entry(at: i64, progress: Option<(f64, f64)>) -> Entry {
    Entry {
        media: MediaRecord {
            id: movie().media_id,
            title: "Movie".into(),
            original_title: None,
            year: None,
            kind: MediaKind::Movie,
            description: String::new(),
            poster_url: None,
            attribution: "Trakt".into(),
        },
        episode: None,
        at,
        remote: at,
        progress,
    }
}
fn open() -> (tempfile::TempDir, Storage) {
    let dir = tempfile::tempdir().unwrap();
    let db = Storage::open(&dir.path().join("kadr.db")).unwrap();
    (dir, db)
}
#[test]
fn deferred_pause_does_not_block_independent_writes_or_leak_between_accounts() {
    let (_dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    db.trakt_change(&[movie()], "pause", 10, 0.175).unwrap();
    let op = db.trakt_pending("a").unwrap().unwrap();
    db.trakt_defer("a", op.id).unwrap();
    db.trakt_change(&[movie()], "rate", 11, 8.).unwrap();
    assert_eq!(db.trakt_pending("a").unwrap().unwrap().kind, "rate");
    assert_eq!(db.trakt_deferred("a").unwrap().as_deref(), Some("pause"));
    db.trakt_option(1, false).unwrap();
    assert_eq!(db.trakt_deferred("a").unwrap(), None);
    db.trakt_option(1, true).unwrap();
    db.trakt_connect("b", "B", "", false).unwrap();
    assert_eq!(db.trakt_deferred("a").unwrap(), None);
    assert_eq!(db.trakt_deferred("b").unwrap(), None);
}

#[test]
fn disconnected_data_survives_and_queues_are_isolated_after_restart() {
    let (dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    db.trakt_change(&[movie()], "watch", 100, 100.).unwrap();
    db.trakt_disconnect().unwrap();
    assert!(db.trakt_marks().unwrap().watched.contains(&movie()));
    assert!(db.trakt_pending("a").unwrap().is_none());
    drop(db);
    let mut db = Storage::open(&dir.path().join("kadr.db")).unwrap();
    db.trakt_connect("b", "B", "", true).unwrap();
    assert!(db.trakt_marks().unwrap().watched.is_empty());
    assert!(db.history(10).unwrap().is_empty());
    assert!(db.trakt_pending("b").unwrap().is_none());
    assert!(db.trakt_apply("a", Changes::default(), "{}", 123).is_err());
    db.trakt_connect("a", "A", "", false).unwrap();
    assert_eq!(db.history(10).unwrap().len(), 1);
    let op = db.trakt_pending("a").unwrap().unwrap();
    assert_eq!(op.target, movie());
    db.trakt_ack("a", &op, Some(123)).unwrap();
    assert!(db.trakt_pending("a").unwrap().is_none());
}
#[test]
fn merge_matches_time_and_id_import_never_posts_old_views() {
    for merge in [false, true] {
        let (_dir, mut db) = open();
        db.trakt_change(&[movie()], "watch", 10, 100.).unwrap();
        db.trakt_connect("a", "A", "", merge).unwrap();
        let pending = db.trakt_pending("a").unwrap();
        assert_eq!(pending.is_some(), merge);
        db.trakt_apply(
            "a",
            Changes {
                history: Some(vec![entry(10, None), entry(20, None), entry(20, None)]),
                ..Default::default()
            },
            "{}",
            25,
        )
        .unwrap();
        assert_eq!(db.history(10).unwrap()[0].last_opened_at, Some(20));
        if let Some(op) = pending {
            assert_eq!(db.trakt_remote("a", &op).unwrap(), Some(10));
            db.trakt_ack("a", &op, Some(10)).unwrap();
        }
        db.trakt_apply(
            "a",
            Changes {
                history: Some(vec![entry(10, None)]),
                ..Default::default()
            },
            "{}",
            30,
        )
        .unwrap();
        assert_eq!(db.history(10).unwrap()[0].last_opened_at, Some(10));
        db.trakt_apply(
            "a",
            Changes {
                history: Some(vec![]),
                ..Default::default()
            },
            "{}",
            40,
        )
        .unwrap();
        assert!(db.trakt_marks().unwrap().watched.is_empty());
        assert!(db.history(10).unwrap().is_empty());
    }
}
#[test]
fn newer_pause_wins_and_completed_play_suppresses_stale_resume() {
    let (_dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    db.save_progress(&PlaybackProgress {
        target: movie(),
        source_id: SourceId::new("file:1").unwrap(),
        position_seconds: 15.,
        duration_seconds: Some(60.),
        updated_at: 20,
        completed: false,
        origin: ProgressOrigin::Mpv,
    })
    .unwrap();
    db.trakt_change(&[movie()], "pause", 20, 25.).unwrap();
    let op = db.trakt_pending("a").unwrap().unwrap();
    for (at, winner) in [(10, 15.), (30, 40.)] {
        db.trakt_apply(
            "a",
            Changes {
                playback: Some(vec![entry(at, Some((40., 60.)))]),
                ..Default::default()
            },
            "{}",
            at,
        )
        .unwrap();
        assert_eq!(db.trakt_newer(&op).unwrap(), at > 20);
        assert_eq!(
            db.resume_items(1).unwrap()[0].action,
            ResumeAction::Continue {
                position_seconds: winner,
                duration_seconds: Some(60.)
            }
        );
    }
    db.trakt_apply(
        "a",
        Changes {
            history: Some(vec![entry(35, None)]),
            ..Default::default()
        },
        "{}",
        40,
    )
    .unwrap();
    assert!(db.resume_items(1).unwrap().is_empty());
}
#[test]
fn pending_removals_override_remote_snapshot() {
    let (_dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    for action in ["watch", "unwatch", "add", "remove"] {
        db.trakt_change(&[movie()], action, 20, 100.).unwrap();
    }
    db.trakt_apply(
        "a",
        Changes {
            history: Some(vec![entry(19, None)]),
            list: Some(vec![entry(19, None)]),
            ..Default::default()
        },
        "{}",
        21,
    )
    .unwrap();
    let marks = db.trakt_marks().unwrap();
    assert!(marks.listed.is_empty() && marks.watched.is_empty());
    for kind in ["unwatch", "remove"] {
        let op = db.trakt_pending("a").unwrap().unwrap();
        assert_eq!(op.kind, kind);
        db.trakt_ack("a", &op, None).unwrap();
    }
    assert!(db.trakt_pending("a").unwrap().is_none());
}

#[test]
fn incremental_history_keeps_older_plays_and_newer_rewatch() {
    let (_dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    for at in [1, 2, 3] {
        db.trakt_apply(
            "a",
            Changes {
                history: Some(vec![entry(at, None)]),
                append: at > 1,
                ..Default::default()
            },
            "{}",
            at,
        )
        .unwrap();
    }
    assert_eq!(db.trakt_history_boundary("a").unwrap(), (3, 3));
    db.trakt_change(&[movie()], "stop", 4, 79.).unwrap();
    db.trakt_change(&[movie()], "stop", 5, 83.).unwrap();
    let op = db.trakt_pending("a").unwrap().unwrap();
    assert!(db.trakt_attempt("a", op.id, 8).unwrap());
    assert_eq!(db.trakt_pending("a").unwrap().unwrap().attempt, Some(8));
    assert_eq!(db.history(10).unwrap()[0].last_opened_at, Some(5));
}

#[test]
fn season_marks_are_isolated_and_watchlist_does_not_change_favorites() {
    let (_dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    let show = MediaId::new("trakt:show:56").unwrap();
    let episodes = (1..=4)
        .map(|n| PlaybackTarget {
            media_id: show.clone(),
            episode: Some(EpisodeKey::new(1, n).unwrap()),
        })
        .collect::<Vec<_>>();
    db.trakt_change(
        &[PlaybackTarget {
            media_id: show.clone(),
            episode: None,
        }],
        "add",
        1,
        0.,
    )
    .unwrap();
    assert!(db.favorites().unwrap().is_empty());
    db.trakt_change(&episodes, "watch", 3, 100.).unwrap();
    db.trakt_change(&episodes[1..2], "unwatch", 4, 100.)
        .unwrap();
    let marks = db.trakt_marks().unwrap();
    assert_eq!(marks.watched.len(), 3);
    assert!(!marks.watched.contains(&episodes[1]));
    assert_eq!(db.trakt_started().unwrap(), ["trakt:show:56"]);
}

fn measured(target: PlaybackTarget, position: f64, origin: ProgressOrigin) -> PlaybackProgress {
    PlaybackProgress {
        target,
        source_id: SourceId::new("local:video").unwrap(),
        position_seconds: position,
        duration_seconds: Some(100.),
        updated_at: 120,
        completed: false,
        origin,
    }
}

#[test]
fn continue_watching_orders_local_episodes_and_trakt_movies_together() {
    let (_dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    let episode = PlaybackTarget {
        media_id: MediaId::new("trakt:show:56").unwrap(),
        episode: Some(EpisodeKey::new(2, 3).unwrap()),
    };
    db.save_progress(&measured(episode.clone(), 32., ProgressOrigin::Kadr))
        .unwrap();
    for (at, expected) in [(110, [episode.clone(), movie()]), (130, [movie(), episode])] {
        db.trakt_apply(
            "a",
            Changes {
                playback: Some(vec![entry(at, Some((40., 100.)))]),
                ..Default::default()
            },
            "{}",
            at,
        )
        .unwrap();
        let targets = db
            .resume_items(10)
            .unwrap()
            .into_iter()
            .map(|item| item.target)
            .collect::<Vec<_>>();
        assert_eq!(targets, expected);
    }
}

#[test]
fn first_merge_sends_a_single_play_instead_of_a_stale_pause() {
    let (_dir, mut db) = open();
    db.save_progress(&measured(movie(), 85., ProgressOrigin::Mpv))
        .unwrap();
    db.trakt_change(&[movie()], "stop", 121, 85.).unwrap();
    db.trakt_connect("a", "A", "", true).unwrap();
    let op = db.trakt_pending("a").unwrap().unwrap();
    assert_eq!((op.kind.as_str(), op.at), ("watch", 121));
    assert!(db.resume_items(1).unwrap().is_empty());
    assert_eq!(db.trakt_local_plays().unwrap(), 0);
    db.trakt_ack("a", &op, Some(12)).unwrap();
    assert!(db.trakt_pending("a").unwrap().is_none());
}

#[test]
fn import_then_opt_in_preserves_original_episode_time_and_does_not_duplicate() {
    let (_dir, mut db) = open();
    let ep = PlaybackTarget {
        media_id: MediaId::new("trakt:show:56").unwrap(),
        episode: Some(EpisodeKey::new(1, 7).unwrap()),
    };
    db.save_progress(&measured(ep.clone(), 80., ProgressOrigin::Kadr))
        .unwrap();
    db.save_progress(&measured(movie(), 79., ProgressOrigin::Mpv))
        .unwrap();
    db.trakt_connect("a", "A", "", false).unwrap();
    assert_eq!(db.trakt_marks().unwrap().watched, [ep.clone()].into());
    assert!(db.trakt_pending("a").unwrap().is_none());
    assert_eq!(db.trakt_local_plays().unwrap(), 1);
    assert_eq!(db.trakt_merge_history().unwrap(), 1);
    assert_eq!(db.trakt_merge_history().unwrap(), 0);
    let op = db.trakt_pending("a").unwrap().unwrap();
    assert_eq!((op.target, op.at), (ep, 120));
    assert_eq!(db.resume_items(1).unwrap()[0].target, movie());
}

#[test]
fn migration_recovers_measured_movies_for_existing_import_only_accounts() {
    let (dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    db.save_progress(&measured(movie(), 90., ProgressOrigin::Mpv))
        .unwrap();
    drop(db);
    let path = dir.path().join("kadr.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", 23)
        .unwrap();
    let mut db = Storage::open(&path).unwrap();
    assert_eq!(db.trakt_local_plays().unwrap(), 1);
    assert!(db.trakt_pending("a").unwrap().is_none());
    db.trakt_connect("b", "B", "", true).unwrap();
    assert_eq!(db.trakt_merge_history().unwrap(), 0);
    assert!(db.trakt_marks().unwrap().watched.is_empty());
    db.trakt_connect("a", "A", "", true).unwrap();
    assert_eq!(db.trakt_pending("a").unwrap().unwrap().at, 120);
}

#[test]
fn unknown_source_and_external_player_without_telemetry_do_not_become_watched() {
    let (_dir, mut db) = open();
    db.save_progress(&measured(movie(), 95., ProgressOrigin::Vlc))
        .unwrap();
    let local = PlaybackTarget {
        media_id: MediaId::new("source:abc").unwrap(),
        episode: None,
    };
    db.save_progress(&measured(local, 95., ProgressOrigin::Kadr))
        .unwrap();
    db.trakt_connect("a", "A", "", true).unwrap();
    assert!(db.trakt_pending("a").unwrap().is_none());
    assert!(db.trakt_marks().unwrap().watched.is_empty());
}

#[test]
fn feedback_survives_offline_replaces_stale_changes_and_is_account_scoped() {
    let (dir, mut db) = open();
    let id = movie().media_id.as_str().to_owned();
    db.trakt_change(&[movie()], "rate", 10, 6.).unwrap();
    db.trakt_connect("a", "A", "", true).unwrap();
    assert_eq!(db.trakt_pending("a").unwrap().unwrap().percent, 6.);
    db.trakt_change(&[movie()], "rate", 11, 9.).unwrap();
    assert!(db.trakt_change(&[movie()], "rate", 12, 11.).is_err());
    let snapshot = || Changes {
        ratings: Some(vec![(id.clone(), 3, 6)]),
        ..Default::default()
    };
    db.trakt_apply("a", snapshot(), "{}", 13).unwrap();
    drop(db);
    let mut db = Storage::open(&dir.path().join("kadr.db")).unwrap();
    assert_eq!(db.trakt_marks().unwrap().ratings[&id], 9);
    let op = db.trakt_pending("a").unwrap().unwrap();
    assert_eq!(op.percent, 9.);
    db.trakt_ack("a", &op, None).unwrap();
    assert!(db.trakt_pending("a").unwrap().is_none());
    db.trakt_apply("a", snapshot(), "{}", 14).unwrap();
    assert_eq!(db.trakt_marks().unwrap().ratings[&id], 3);
    db.trakt_change(&[movie()], "rate", 15, 0.).unwrap();
    db.trakt_apply("a", snapshot(), "{}", 16).unwrap();
    assert!(db.trakt_marks().unwrap().ratings.is_empty());
    db.trakt_change(&[movie()], "dismiss", 17, 0.).unwrap();
    assert!(db.trakt_marks().unwrap().dismissed.contains(&id));
    db.trakt_connect("b", "B", "", false).unwrap();
    assert!(db.trakt_marks().unwrap().dismissed.is_empty());
    assert!(db.trakt_pending("b").unwrap().is_none());
}

#[test]
fn deleting_one_rewatch_survives_a_stale_snapshot_and_restarts() {
    let (dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    let snapshot = || Changes {
        history: Some(vec![entry(10, None), entry(20, None)]),
        ..Default::default()
    };
    db.trakt_apply("a", snapshot(), "{}", 25).unwrap();
    let rows = db.history_page(0).unwrap();
    assert_eq!(
        rows.iter()
            .map(|(item, _)| item.opened_at)
            .collect::<Vec<_>>(),
        [Some(20), Some(10)]
    );
    db.remove_history_entry(&movie(), 20).unwrap();
    db.trakt_apply("a", snapshot(), "{}", 30).unwrap();
    drop(db);
    let mut db = Storage::open(&dir.path().join("kadr.db")).unwrap();
    let op = db.trakt_pending("a").unwrap().unwrap();
    assert_eq!(op.kind, "delete_play");
    assert_eq!(db.removal_id(op.id).unwrap(), Some(20));
    assert!(db.trakt_marks().unwrap().watched.contains(&movie()));
    assert_eq!(db.history_page(0).unwrap().len(), 1);
    db.trakt_ack("a", &op, None).unwrap();
    assert_eq!(db.removal_id(op.id).unwrap(), None);
    db.remove_history_entry(&movie(), 10).unwrap();
    assert!(db.trakt_marks().unwrap().watched.is_empty());
    assert!(db.history_page(0).unwrap().is_empty());
}

#[test]
fn offline_category_controls_pause_and_resume_only_the_selected_writes() {
    let (dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    db.trakt_apply("a", Changes::default(), r#"{"all":"time"}"#, 20)
        .unwrap();
    for index in 0..6 {
        db.trakt_option(index, false).unwrap();
    }
    db.trakt_change(&[movie()], "watch", 35, 100.).unwrap();
    db.trakt_change(&[movie()], "add", 36, 0.).unwrap();
    db.trakt_change(&[movie()], "rate", 37, 8.).unwrap();
    db.trakt_change(&[movie()], "start", 38, 1.).unwrap();
    db.trakt_change(&[movie()], "pause", 39, 2.).unwrap();
    drop(db);
    let mut db = Storage::open(&dir.path().join("kadr.db")).unwrap();
    assert_eq!(db.trakt_account().unwrap().options, [false; 6]);
    assert!(db.trakt_pending("a").unwrap().is_none());
    db.trakt_option(1, true).unwrap();
    db.trakt_apply("a", Changes::default(), r#"{"all":"time"}"#, 40)
        .unwrap();
    assert_eq!(db.trakt_account().unwrap().synced, 40);
    for (index, kind) in [(4, "rate"), (3, "add"), (0, "watch")] {
        db.trakt_option(index, true).unwrap();
        let op = db.trakt_pending("a").unwrap().unwrap();
        assert_eq!(op.kind, kind);
        db.trakt_ack("a", &op, Some(12)).unwrap();
    }
    assert!(
        db.trakt_account()
            .unwrap()
            .activities
            .contains("resume_history")
    );
    db.trakt_option(1, true).unwrap();
    db.trakt_change(&[movie()], "start", 40, 10.).unwrap();
    assert!(db.trakt_pending("a").unwrap().is_none());
    db.trakt_change(&[movie()], "stop", 45, 90.).unwrap();
    assert_eq!(db.trakt_pending("a").unwrap().unwrap().kind, "watch");
}

#[test]
fn history_paging_keeps_play_dates_and_does_not_duplicate_opens() {
    let (_dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    db.trakt_apply(
        "a",
        Changes {
            history: Some((1..=107).map(|at| entry(at, None)).collect()),
            ..Default::default()
        },
        "{}",
        108,
    )
    .unwrap();
    let first = db.history_page(0).unwrap();
    let last = db.history_page(1).unwrap();
    assert_eq!(first.len(), 101);
    assert_eq!(first[99].0.opened_at, Some(8));
    assert_eq!(last[0].0.opened_at, Some(7));
    assert_eq!(last.len(), 7);
}

#[test]
fn unsubmitted_play_can_be_removed_without_a_network_delete() {
    let (_dir, mut db) = open();
    db.trakt_connect("a", "A", "", true).unwrap();
    db.trakt_change(&[movie()], "watch", 40, 100.).unwrap();
    db.remove_history_entry(&movie(), 40).unwrap();
    assert!(db.trakt_pending("a").unwrap().is_none());
}

#[test]
fn dropping_a_movie_replaces_pending_progress_and_can_be_undone_after_sync() {
    let (dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    db.trakt_apply(
        "a",
        Changes {
            playback: Some(vec![entry(80, Some((25., 100.)))]),
            ..Default::default()
        },
        "{}",
        90,
    )
    .unwrap();
    db.trakt_change(&[movie()], "pause", 90, 25.).unwrap();
    let id = movie().media_id;
    db.set_resume_hidden(&id, true).unwrap();
    db.set_resume_hidden(&id, true).unwrap();
    assert!(db.resume_items(1).unwrap().is_empty());
    drop(db);
    let mut db = Storage::open(&dir.path().join("kadr.db")).unwrap();
    db.trakt_option(1, false).unwrap();
    assert!(db.trakt_pending("a").unwrap().is_none());
    db.trakt_option(1, true).unwrap();
    let op = db.trakt_pending("a").unwrap().unwrap();
    assert_eq!(op.kind, "clear_playback");
    db.trakt_ack("a", &op, None).unwrap();
    assert!(db.trakt_pending("a").unwrap().is_none());
    db.trakt_apply(
        "a",
        Changes {
            playback: Some(vec![]),
            ..Default::default()
        },
        "{}",
        110,
    )
    .unwrap();
    db.set_resume_hidden(&id, false).unwrap();
    assert_eq!(db.resume_items(1).unwrap()[0].target, movie());
    let op = db.trakt_pending("a").unwrap().unwrap();
    assert_eq!((op.kind.as_str(), op.percent), ("pause", 25.));
    assert!(db.trakt_marks().unwrap().watched.is_empty());
}

#[test]
fn a_new_movie_session_on_another_device_restores_dropped_progress() {
    let (_dir, mut db) = open();
    db.trakt_connect("a", "A", "", false).unwrap();
    let snapshot = |at| Changes {
        playback: Some(vec![entry(at, Some((25., 100.)))]),
        ..Default::default()
    };
    db.trakt_apply("a", snapshot(80), "{}", 90).unwrap();
    db.set_resume_hidden(&movie().media_id, true).unwrap();
    let op = db.trakt_pending("a").unwrap().unwrap();
    db.trakt_apply("a", snapshot(81), "{}", 100).unwrap();
    assert!(db.resume_items(1).unwrap().is_empty());
    db.trakt_ack("a", &op, None).unwrap();
    db.trakt_apply("a", snapshot(op.at + 1), "{}", op.at + 2)
        .unwrap();
    assert_eq!(db.resume_items(1).unwrap()[0].target, movie());
}

#[test]
fn show_drop_is_account_scoped_and_local_changes_win_until_acknowledged() {
    let (_dir, mut db) = open();
    let id = MediaId::new("trakt:show:56").unwrap();
    let shows = [id.as_str().to_owned()].into();
    let empty = Default::default();
    db.trakt_connect("a", "A", "", false).unwrap();
    db.set_resume_hidden(&id, true).unwrap();
    db.trakt_dropped("a", &shows, &empty).unwrap();
    assert_eq!(db.hidden_titles().unwrap(), shows);
    assert_eq!(db.trakt_pending("a").unwrap().unwrap().kind, "drop");
    db.trakt_connect("b", "B", "", false).unwrap();
    assert!(db.hidden_titles().unwrap().is_empty());
    assert!(db.trakt_pending("b").unwrap().is_none());
    db.trakt_connect("a", "A", "", false).unwrap();
    db.set_resume_hidden(&id, false).unwrap();
    db.trakt_dropped("a", &empty, &shows).unwrap();
    assert!(db.hidden_titles().unwrap().is_empty());
    let op = db.trakt_pending("a").unwrap().unwrap();
    assert_eq!(op.kind, "undrop");
    db.trakt_ack("a", &op, None).unwrap();
    db.trakt_dropped("a", &empty, &shows).unwrap();
    assert_eq!(db.hidden_titles().unwrap(), shows);
    db.trakt_dropped("a", &shows, &empty).unwrap();
    assert!(db.hidden_titles().unwrap().is_empty());
    assert!(db.trakt_pending("a").unwrap().is_none());
}

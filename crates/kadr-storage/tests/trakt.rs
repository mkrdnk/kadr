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

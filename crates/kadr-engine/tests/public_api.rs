//! Public API smoke tests: no UI, network requests, players or storage imports.
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

use kadr_engine::{
    AsyncState, Command, Engine, EngineDirectories, Event, PlayerChoice, PlayerPreference,
    Settings, SettingsPatch, SettingsResult, SettingsSection, SettingsState, SourcePreferences,
    ThemePreference, UserSettings,
};

fn directories(root: &std::path::Path) -> EngineDirectories {
    EngineDirectories {
        data_directory: root.join("data"),
        config_directory: root.join("config"),
        cache_directory: root.join("cache"),
    }
}

fn wait(
    events: &mut futures_channel::mpsc::UnboundedReceiver<Event>,
    predicate: impl Fn(&Event) -> bool,
) -> Event {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        assert!(Instant::now() < deadline, "engine event timeout");
        if let Ok(event) = events.try_recv() {
            if predicate(&event) {
                return event;
            }
        } else {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn starts_updates_preferences_and_restarts_using_only_public_api() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    let initial = wait(&mut events, |event| matches!(event, Event::Ready { .. }));
    let Event::Ready {
        mut settings,
        cache,
    } = initial
    else {
        unreachable!()
    };
    assert_eq!(settings, Settings::default());
    assert_eq!(cache.unwrap().active_leases, 0);
    settings.catalog_enabled = false;
    settings.network.max_connections = 7;
    assert!(engine.dispatch(Command::UpdateSettings(settings.clone())));
    wait(
        &mut events,
        |event| matches!(event, Event::PreferencesSaved(value) if value == &settings),
    );
    engine.cancel();
    assert!(engine.join());
    assert!(engine.join(), "join must be idempotent");
    assert!(root.path().join("data/kadr.sqlite3").is_file());
    assert!(root.path().join("config").is_dir());
    assert!(root.path().join("cache").is_dir());

    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    wait(
        &mut events,
        |event| matches!(event, Event::Ready { settings: value, .. } if value == &settings),
    );
    assert!(engine.join());
}

#[test]
fn sidebar_and_automatic_discovery_preferences_persist_without_enabling_network() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    let Event::Ready { mut settings, .. } =
        wait(&mut events, |event| matches!(event, Event::Ready { .. }))
    else {
        unreachable!()
    };
    assert!(!settings.sidebar_collapsed);
    assert!(!settings.network.torrents_enabled);
    let Event::SourcePreferences(mut preferences) = wait(&mut events, |event| {
        matches!(event, Event::SourcePreferences(_))
    }) else {
        unreachable!()
    };
    assert!(!preferences.auto_discover);
    preferences.auto_discover = true;
    assert!(engine.dispatch(Command::SetSourcePreferences(preferences.clone())));
    wait(
        &mut events,
        |event| matches!(event, Event::SourcePreferences(saved) if saved == &preferences),
    );
    assert!(engine.dispatch(Command::SetSidebarCollapsed(true)));
    wait(&mut events, |event| {
        matches!(event, Event::SidebarCollapsed(true))
    });
    // A preferences form opened before the toggle must not restore its stale
    // sidebar value when saving otherwise unchanged settings.
    assert!(engine.dispatch(Command::UpdateSettings(settings.clone())));
    settings.sidebar_collapsed = true;
    wait(
        &mut events,
        |event| matches!(event, Event::PreferencesSaved(saved) if saved == &settings),
    );
    assert!(engine.join());

    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    wait(
        &mut events,
        |event| matches!(event, Event::Ready { settings: saved, .. } if saved == &settings),
    );
    wait(
        &mut events,
        |event| matches!(event, Event::SourcePreferences(saved) if saved == &preferences),
    );
    assert!(engine.dispatch(Command::SetSidebarCollapsed(false)));
    wait(&mut events, |event| {
        matches!(event, Event::SidebarCollapsed(false))
    });
    assert!(engine.dispatch(Command::SetSourcePreferences(SourcePreferences::default())));
    wait(
        &mut events,
        |event| matches!(event, Event::SourcePreferences(saved) if saved == &SourcePreferences::default()),
    );
    assert!(engine.join());

    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    settings.sidebar_collapsed = false;
    wait(
        &mut events,
        |event| matches!(event, Event::Ready { settings: saved, .. } if saved == &settings),
    );
    wait(
        &mut events,
        |event| matches!(event, Event::SourcePreferences(saved) if saved == &SourcePreferences::default()),
    );
    assert!(engine.join());
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(
            event,
            Event::BrowseState(_) | Event::SourceDiscovery { .. } | Event::PlaybackActive(true)
        ));
    }
}

#[test]
fn credentials_cannot_start_login_without_a_selected_rutracker_offer() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    wait(&mut events, |event| matches!(event, Event::Ready { .. }));
    assert!(engine.dispatch(Command::SignInRuTracker {
        username: "test user".into(),
        password: "test credential".into(),
    }));
    wait(&mut events, |event| {
        matches!(
            event,
            Event::RuTrackerLogin {
                message: None,
                pending: false
            }
        )
    });
    assert!(engine.join());
}

#[test]
fn browse_is_explicit_and_uses_its_own_gated_event_stream() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    wait(&mut events, |event| matches!(event, Event::Ready { .. }));
    assert!(engine.join());
    while let Ok(event) = events.try_recv() {
        assert!(
            !matches!(event, Event::BrowseState(_)),
            "startup must not browse"
        );
    }

    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    wait(&mut events, |event| matches!(event, Event::Ready { .. }));
    assert!(engine.dispatch(Command::UpdateSettings(Settings {
        catalog_enabled: false,
        ..Settings::default()
    })));
    // Settings disablement also clears browse presentation with an error.
    wait(&mut events, |event| {
        matches!(event, Event::BrowseState(AsyncState::Error(_)))
    });
    // Drain all earlier settings feedback before testing request event isolation.
    assert!(engine.join());
    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    wait(&mut events, |event| matches!(event, Event::Ready { .. }));
    assert!(engine.dispatch(Command::Browse));
    wait(&mut events, |event| {
        matches!(event, Event::BrowseState(AsyncState::Loading))
    });
    let result = wait(&mut events, |event| {
        assert!(!matches!(
            event,
            Event::SearchState(_) | Event::SourcesState(_)
        ));
        matches!(event, Event::BrowseState(AsyncState::Error(_)))
    });
    assert!(
        matches!(result, Event::BrowseState(AsyncState::Error(message)) if !message.is_empty())
    );
    assert!(engine.dispatch(Command::OpenMediaDetails {
        id: "trakt:movie:123".into(),
        request: 17,
    }));
    let response = wait(&mut events, |event| {
        assert!(!matches!(
            event,
            Event::SearchState(_) | Event::MediaSelected { .. }
        ));
        matches!(event, Event::MediaDetails { .. })
    });
    assert!(matches!(
        response,
        Event::MediaDetails { request: 17, result: Err(message) } if !message.is_empty()
    ));
    assert!(engine.dispatch(Command::Cancel));
    wait(&mut events, |event| {
        assert!(!matches!(event, Event::BrowseState(_)));
        matches!(event, Event::SearchState(AsyncState::Ready(_)))
    });
    assert!(engine.join());
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, Event::BrowseState(_)));
    }
}

#[test]
fn rejected_catalog_disable_preserves_the_applied_catalog_setting() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    wait(&mut events, |event| matches!(event, Event::Ready { .. }));
    let defaults = Settings::default();
    let invalid = Settings {
        catalog_enabled: false,
        network: kadr_engine::NetworkLimits {
            max_connections: 0,
            ..defaults.network
        },
        ..defaults
    };
    assert!(engine.dispatch(Command::UpdateSettings(invalid)));
    let rejected = wait(&mut events, |event| {
        assert!(!matches!(event, Event::BrowseState(_)));
        matches!(event, Event::PreferencesRejected { .. })
    });
    assert!(matches!(
        rejected,
        Event::PreferencesRejected { settings, .. } if settings.catalog_enabled
    ));
    assert!(engine.join());
}

#[test]
fn catalog_proxy_and_build_availability_are_reported_without_persisting_an_id() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    let initial = state(&mut events);
    assert!(initial.settings.catalog_enabled);
    assert_eq!(
        initial.catalog_available,
        option_env!("KADR_TRAKT_CLIENT_ID").is_some_and(|id| {
            !id.is_empty()
                && id.len() <= 256
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
    );

    assert!(engine.dispatch(Command::UpdateSettings(Settings {
        trakt_client_id: Some("runtime-override-fixture".into()),
        ..Settings::default()
    })));
    assert!(
        matches!(wait(&mut events, |event| matches!(event, Event::PreferencesRejected { .. })),
            Event::PreferencesRejected { settings, message }
            if settings.trakt_client_id.is_none() && message.contains("сборку")
        )
    );

    // Both branches end locally. An empty query reaches validation only when
    // the actual Trakt client received an ID from the build.
    assert!(engine.dispatch(Command::Search("".into())));
    let response = wait(&mut events, |event| {
        matches!(event, Event::SearchState(AsyncState::Error(_)))
    });
    let expected = if initial.catalog_available {
        "Введите название"
    } else {
        "недоступен в этой сборке"
    };
    assert!(
        matches!(response, Event::SearchState(AsyncState::Error(message)) if message.contains(expected))
    );
    assert!(engine.dispatch(Command::SearchTitles {
        request: 18,
        query: String::new(),
    }));
    assert!(matches!(
        wait(&mut events, |event| {
            assert!(!matches!(event, Event::SearchState(_)));
            matches!(event, Event::TitleSearch { .. })
        }),
        Event::TitleSearch { request: 18, result: Err(message) } if message.contains(expected)
    ));

    let proxy = Some("socks5h://127.0.0.1:1080".into());
    let saved = patch(
        &mut engine,
        &mut events,
        1,
        SettingsPatch::CatalogProxy(proxy.clone()),
    );
    assert_eq!(saved.result, Ok(()));
    assert_eq!(saved.state.settings.catalog_proxy, proxy);
    let rejected = patch(
        &mut engine,
        &mut events,
        2,
        SettingsPatch::CatalogProxy(Some("http://user:password@proxy.example:8080".into())),
    );
    let message = rejected.result.unwrap_err();
    assert_eq!(rejected.state.settings.catalog_proxy, proxy);
    assert!(message.contains("прокси"));
    assert!(!message.contains("proxy.example") && !message.contains("password"));
    assert_eq!(
        patch(
            &mut engine,
            &mut events,
            3,
            SettingsPatch::CatalogEnabled(false)
        )
        .result,
        Ok(())
    );
    assert!(engine.join());

    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    let restarted = state(&mut events);
    assert_eq!(restarted.catalog_available, initial.catalog_available);
    assert!(!restarted.settings.catalog_enabled);
    assert_eq!(restarted.settings.catalog_proxy, proxy);
    assert_eq!(
        patch(
            &mut engine,
            &mut events,
            4,
            SettingsPatch::CatalogProxy(None)
        )
        .result,
        Ok(())
    );
    assert!(engine.join());
    let file = std::fs::read_to_string(root.path().join("config/settings.toml")).unwrap();
    assert!(!file.contains("runtime-override-fixture"));
}

fn state(events: &mut futures_channel::mpsc::UnboundedReceiver<Event>) -> SettingsState {
    let Event::SettingsState(state) =
        wait(events, |event| matches!(event, Event::SettingsState(_)))
    else {
        unreachable!()
    };
    state
}

fn patch(
    engine: &mut Engine,
    events: &mut futures_channel::mpsc::UnboundedReceiver<Event>,
    request: u64,
    patch: SettingsPatch,
) -> SettingsResult {
    assert!(engine.dispatch(Command::PatchSettings { request, patch }));
    let Event::SettingsResult(result) = wait(
        events,
        |event| matches!(event, Event::SettingsResult(result) if result.request == request),
    ) else {
        unreachable!()
    };
    result
}

#[test]
fn field_patch_merges_disk_without_activating_an_unrelated_manual_edit() {
    use std::fs;

    let root = tempfile::tempdir().unwrap();
    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    let initial = state(&mut events);
    assert_eq!(initial.settings, UserSettings::default());
    let file = root.path().join("config/settings.toml");
    fs::write(
        &file,
        "[playback]\nplayer = 'vlc' # from editor\n[extensions]\nflag = true\n",
    )
    .unwrap();

    let result = patch(
        &mut engine,
        &mut events,
        1,
        SettingsPatch::PreferredResolution(Some(720)),
    );
    assert_eq!(result.result, Ok(()));
    assert_eq!(result.state.settings.preferred_resolution, Some(720));
    assert_eq!(result.state.settings.default_player, PlayerChoice::Auto);
    let on_disk = fs::read_to_string(&file).unwrap();
    assert!(on_disk.contains("player = 'vlc' # from editor"));
    assert!(on_disk.contains("flag = true"));
    assert!(engine.join());

    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    let restarted = state(&mut events);
    assert_eq!(
        restarted.settings.default_player,
        PlayerChoice::Explicit(PlayerPreference::Vlc)
    );
    assert_eq!(restarted.settings.preferred_resolution, Some(720));

    let result = patch(
        &mut engine,
        &mut events,
        2,
        SettingsPatch::ResetSection(SettingsSection::Catalog),
    );
    assert_eq!(result.result, Ok(()));
    assert_eq!(result.state.settings, restarted.settings);
    let reset = patch(
        &mut engine,
        &mut events,
        3,
        SettingsPatch::ResetSection(SettingsSection::Playback),
    );
    assert_eq!(reset.result, Ok(()));
    assert_eq!(reset.state.settings, UserSettings::default());
    assert!(fs::read_to_string(file).unwrap().contains("flag = true"));
    assert!(engine.join());
}

#[test]
fn theme_patch_is_acknowledged_persisted_and_preserved_on_error() {
    use std::fs;

    let root = tempfile::tempdir().unwrap();
    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    assert_eq!(state(&mut events).settings.theme, ThemePreference::System);

    let saved = patch(
        &mut engine,
        &mut events,
        1,
        SettingsPatch::Theme(ThemePreference::Dark),
    );
    assert_eq!(saved.result, Ok(()));
    assert_eq!(saved.state.settings.theme, ThemePreference::Dark);
    assert_eq!(saved.state.effective.theme, ThemePreference::Dark);
    assert!(engine.join());

    let (mut engine, mut events) =
        Engine::start_with_directories(directories(root.path())).unwrap();
    let restarted = state(&mut events);
    assert_eq!(restarted.settings.theme, ThemePreference::Dark);
    assert_eq!(restarted.effective.theme, ThemePreference::Dark);

    let invalid = "[appearance]\ntheme = 'invalid'\n";
    fs::write(&restarted.file_path, invalid).unwrap();
    let rejected = patch(
        &mut engine,
        &mut events,
        2,
        SettingsPatch::Theme(ThemePreference::Light),
    );
    assert!(rejected.result.is_err());
    assert!(rejected.state.file_error.is_some());
    assert_eq!(rejected.state.settings, restarted.settings);
    assert_eq!(rejected.state.effective, restarted.effective);
    assert_eq!(fs::read_to_string(restarted.file_path).unwrap(), invalid);
    assert!(engine.join());
}

#[test]
fn rejects_invalid_directories_before_starting_worker() {
    let root = tempfile::tempdir().unwrap();
    for invalid in [
        PathBuf::from("relative"),
        root.path().join("parent/../child"),
        root.path().join("bad\0directory"),
    ] {
        let mut paths = directories(root.path());
        paths.data_directory = invalid;
        let Err(error) = Engine::start_with_directories(paths) else {
            panic!("invalid application directory accepted");
        };
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }
    assert!(!root.path().join("data").exists());
}

mod common;

use std::{fs, path::PathBuf, sync::Barrier};

use kadr_storage::{
    AppPaths, AppState, AppStatePatch, CacheLimit, Error, Language, PlayerChoice, PlayerPreference,
    RateLimit, Settings, SettingsFile, SettingsPatch, SettingsSection, SourcePreferences, Storage,
    SubtitlePreference, ThemePreference, TorznabConfig, UserSettings, WindowBounds, WindowSize,
};
use rusqlite::Connection;

fn profile() -> (tempfile::TempDir, AppPaths, SettingsFile) {
    let root = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_roots(
        root.path().join("data"),
        root.path().join("config"),
        root.path().join("cache"),
    )
    .unwrap();
    let file = SettingsFile::new(&paths);
    (root, paths, file)
}

#[test]
fn interface_language_is_independent_of_audio_and_survives_reopening() {
    let (_root, paths, file) = profile();
    let file = file.with_initial_language(Language::English);
    assert_eq!(file.read_existing().unwrap(), None);
    fs::create_dir_all(paths.config_dir()).unwrap();
    fs::write(file.path(), "[playback]\nlanguage = \"ru\"\n").unwrap();

    let mut storage = Storage::open_default(&paths).unwrap();
    assert_eq!(
        file.load_or_migrate(&mut storage).unwrap().language,
        Language::Russian
    );
    file.patch(&mut storage, SettingsPatch::Language(Language::English))
        .unwrap();
    drop(storage);

    let saved = file.read_existing().unwrap().unwrap();
    assert_eq!(saved.language, Language::English);
    assert_eq!(saved.preferred_language.as_deref(), Some("ru"));
    let document = fs::read_to_string(file.path()).unwrap();
    assert!(document.contains("[appearance]\nlanguage = \"en\""));
    assert!(document.contains("[playback]\nlanguage = \"ru\""));
}

#[test]
fn remote_preferences_round_trip_in_an_older_settings_file() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    let original = "# Existing profile\n[playback]\nplayer = 'vlc' # Keep me\n[tooling]\nfoo = 1\n";
    fs::write(file.path(), original).unwrap();
    let before = file.load_or_migrate(&mut store).unwrap();
    assert!(!before.remote_enabled);
    assert_eq!(before.remote_interface, None);
    assert_eq!(fs::read_to_string(file.path()).unwrap(), original);

    let interface = Some("wlp0s20f3".into());
    file.patch_many(
        &mut store,
        &[
            SettingsPatch::RemoteInterface(interface.clone()),
            SettingsPatch::RemoteEnabled(true),
        ],
    )
    .unwrap();
    drop(store);

    let mut store = Storage::open_default(&paths).unwrap();
    let saved = file.load_or_migrate(&mut store).unwrap();
    assert_eq!(
        saved,
        UserSettings {
            remote_enabled: true,
            remote_interface: interface.clone(),
            ..before.clone()
        }
    );
    assert!(
        fs::read_to_string(file.path())
            .unwrap()
            .starts_with(original)
    );
    let disabled = file
        .patch(&mut store, SettingsPatch::RemoteEnabled(false))
        .unwrap();
    assert!(!disabled.remote_enabled);
    assert_eq!(disabled.remote_interface, interface);
    file.patch(
        &mut store,
        SettingsPatch::ResetSection(SettingsSection::Remote),
    )
    .unwrap();
    assert_eq!(file.read_existing().unwrap(), Some(before));
}

#[test]
fn migration_preserves_the_previous_section_and_can_store_the_remote_section() {
    let (_root, paths, _file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    let before = store
        .patch_app_state(AppStatePatch::SettingsSection(SettingsSection::Network))
        .unwrap();
    drop(store);
    let db = Connection::open(paths.database_path()).unwrap();
    db.execute_batch(
        "ALTER TABLE app_state DROP COLUMN main_height;
         ALTER TABLE app_state DROP COLUMN main_width;
         ALTER TABLE app_state RENAME COLUMN settings_section TO next_section;
         ALTER TABLE app_state ADD COLUMN settings_section TEXT NOT NULL DEFAULT 'playback'
             CHECK(settings_section IN ('playback', 'catalog', 'network', 'cache', 'about'));
         UPDATE app_state SET settings_section = next_section;
         ALTER TABLE app_state DROP COLUMN next_section;
         PRAGMA user_version = 20;",
    )
    .unwrap();
    drop(db);

    let mut store = Storage::open_default(&paths).unwrap();
    assert_eq!(store.load_app_state().unwrap(), before);
    store
        .patch_app_state(AppStatePatch::SettingsSection(SettingsSection::Remote))
        .unwrap();
    drop(store);
    assert_eq!(
        Storage::open_default(&paths)
            .unwrap()
            .load_app_state()
            .unwrap(),
        AppState {
            settings_section: SettingsSection::Remote,
            ..before
        },
    );
}

#[test]
fn fresh_profile_saves_the_initial_language() {
    let (_root, paths, file) = profile();
    let file = file.with_initial_language(Language::English);
    assert_eq!(file.startup_language(), Language::English);
    assert!(!file.path().exists());

    let mut storage = Storage::open_default(&paths).unwrap();
    let settings = file.load_or_migrate(&mut storage).unwrap();
    assert_eq!(settings.language, Language::English);

    let reopened = SettingsFile::new(&paths).with_initial_language(Language::Russian);
    assert_eq!(reopened.startup_language(), Language::English);
    assert_eq!(reopened.load_or_migrate(&mut storage).unwrap(), settings);
}

#[test]
fn fresh_profile_uses_auto_and_private_config_directory() {
    let (_root, paths, file) = profile();
    assert_eq!(file.path(), paths.config_dir().join("settings.toml"));
    let mut store = Storage::open_default(&paths).unwrap();
    assert!(!file.path().exists());
    let settings = file.load_or_migrate(&mut store).unwrap();
    assert_eq!(settings, UserSettings::default());
    assert_eq!(settings.theme, ThemePreference::System);
    assert_eq!(settings.default_player, PlayerChoice::Auto);
    assert_eq!(settings.cache_limit, CacheLimit::Auto);
    assert_eq!(settings.preferred_resolution, None);
    assert_eq!(settings.preferred_language, None);
    assert_eq!(settings.subtitles, SubtitlePreference::PlayerDefault);
    assert!(settings.prefetch_next_episode);
    assert!(settings.catalog_enabled);
    assert!(!settings.network.torrents_enabled);
    assert_eq!(store.load_app_state().unwrap(), AppState::default());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(file.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(paths.config_dir())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
}

#[test]
fn migrated_profile_keeps_effective_values_and_never_uses_sqlite_again_after_deletion() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    let mut legacy = Settings {
        default_player: PlayerPreference::Vlc,
        cache_limit_bytes: 1 << 29,
        cache_directory: Some(paths.cache_dir().join("custom")),
        catalog_enabled: false,
        catalog_proxy: Some("socks5h://localhost:9050".into()),
        sidebar_collapsed: true,
        ..Settings::default()
    };
    legacy.network.torrents_enabled = true;
    legacy.network.download = RateLimit::Unlimited;
    legacy.network.upload = RateLimit::BytesPerSecond(1 << 18);
    legacy.network.max_connections = 23;
    store.save_settings(&legacy).unwrap();
    let sources = SourcePreferences {
        rutracker_enabled: false,
        commons_enabled: false,
        popcorn_enabled: true,
        auto_discover: true,
        preferred_resolution: Some("1080p".into()),
        preferred_language: Some("en-GB".into()),
        torznab: vec![TorznabConfig {
            name: "Local".into(),
            base_url: "http://localhost:9090/api/".into(),
            api_key_env: Some("KADR_TORZNAB_LOCAL".into()),
            enabled: true,
        }],
    };
    store.save_source_preferences(&sources).unwrap();
    drop(store);
    let raw = Connection::open(paths.database_path()).unwrap();
    common::drop_download_schema(&raw);
    raw.execute_batch(
        "DROP TABLE app_state;
         UPDATE settings SET trakt_client_id = 'retired-id';
         PRAGMA user_version = 14;",
    )
    .unwrap();
    drop(raw);

    let mut store = Storage::open_default(&paths).unwrap();
    let migrated = file.load_or_migrate(&mut store).unwrap();
    assert_eq!(migrated.theme, ThemePreference::System);
    assert_eq!(
        migrated.default_player,
        PlayerChoice::Explicit(PlayerPreference::Vlc)
    );
    assert_eq!(
        migrated.cache_limit,
        CacheLimit::Fixed(legacy.cache_limit_bytes)
    );
    assert_eq!(migrated.cache_directory, legacy.cache_directory);
    assert_eq!(migrated.network, legacy.network);
    assert_eq!(migrated.catalog_enabled, legacy.catalog_enabled);
    assert_eq!(migrated.catalog_proxy, legacy.catalog_proxy);
    assert_eq!(migrated.preferred_resolution, Some(1080));
    assert_eq!(migrated.preferred_language.as_deref(), Some("en-GB"));
    assert_eq!(store.load_source_preferences().unwrap(), sources);
    assert!(store.load_app_state().unwrap().sidebar_collapsed);
    let document = fs::read_to_string(file.path()).unwrap();
    for absent in [
        "trakt_client_id",
        "retired-id",
        "sidebar_collapsed",
        "[sources]",
        "KADR_TORZNAB_LOCAL",
    ] {
        assert!(!document.contains(absent));
    }

    fs::remove_file(file.path()).unwrap();
    drop(store);
    let mut store = Storage::open_default(&paths).unwrap();
    let recovered = file.load_or_migrate(&mut store).unwrap();
    assert_eq!(recovered, UserSettings::recovery_defaults());
    assert_eq!(recovered.theme, ThemePreference::System);
    assert!(store.load_app_state().unwrap().sidebar_collapsed);
}

#[test]
fn v14_profile_with_only_bootstrap_defaults_still_has_explicit_legacy_choices() {
    let (_root, paths, file) = profile();
    drop(Storage::open_default(&paths).unwrap());
    let raw = Connection::open(paths.database_path()).unwrap();
    common::drop_download_schema(&raw);
    raw.execute_batch("DROP TABLE app_state; PRAGMA user_version = 14;")
        .unwrap();
    drop(raw);
    let mut store = Storage::open_default(&paths).unwrap();
    let settings = file.load_or_migrate(&mut store).unwrap();
    assert_eq!(
        settings.default_player,
        PlayerChoice::Explicit(PlayerPreference::Mpv)
    );
    assert_eq!(
        settings.cache_limit,
        CacheLimit::Fixed(Settings::default().cache_limit_bytes)
    );
}

#[test]
fn a_preexisting_valid_document_takes_precedence_over_the_legacy_profile() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    store
        .save_settings(&Settings {
            default_player: PlayerPreference::Kadr,
            ..Settings::default()
        })
        .unwrap();
    let manual = b"[playback]\nplayer = 'vlc' # choice from the file\n";
    fs::write(file.path(), manual).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(file.path(), fs::Permissions::from_mode(0o644)).unwrap();
    }

    let settings = file.load_or_migrate(&mut store).unwrap();
    assert_eq!(
        settings.default_player,
        PlayerChoice::Explicit(PlayerPreference::Vlc)
    );
    assert_eq!(settings.cache_limit, CacheLimit::Auto);
    assert_eq!(settings.theme, ThemePreference::System);
    assert_eq!(fs::read(file.path()).unwrap(), manual);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(file.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    fs::remove_file(file.path()).unwrap();
    assert_eq!(
        file.load_or_migrate(&mut store).unwrap(),
        UserSettings::recovery_defaults()
    );
}

#[test]
fn theme_round_trips_when_patching_an_old_document() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    let original = "[playback]\nplayer = 'vlc' # from editor\n";
    fs::write(file.path(), original).unwrap();

    for (theme, name) in [
        (ThemePreference::Light, "light"),
        (ThemePreference::Dark, "dark"),
        (ThemePreference::System, "system"),
    ] {
        let saved = file.patch(&mut store, SettingsPatch::Theme(theme)).unwrap();
        assert_eq!(saved.theme, theme);
        assert_eq!(file.load_or_migrate(&mut store).unwrap(), saved);
        let contents = fs::read_to_string(file.path()).unwrap();
        assert!(contents.contains(original));
        assert!(contents.contains(&format!("[appearance]\ntheme = \"{name}\"")));
    }
}

#[test]
fn appearance_without_theme_uses_system() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    let original = "[appearance]\n# Reserved for appearance preferences\n";
    fs::write(file.path(), original).unwrap();
    assert_eq!(
        file.load_or_migrate(&mut store).unwrap().theme,
        ThemePreference::System
    );
    assert_eq!(fs::read_to_string(file.path()).unwrap(), original);
}

#[test]
fn invalid_appearance_prevents_theme_patch_and_preserves_the_document() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    for (contents, field) in [
        ("appearance = 'dark'\n", "appearance"),
        ("[appearance]\ntheme = true\n", "theme"),
        ("[appearance]\ntheme = 'invalid'\n", "theme"),
    ] {
        fs::write(file.path(), contents).unwrap();
        assert!(matches!(
            file.load_or_migrate(&mut store),
            Err(Error::InvalidSettingsFile(key)) if key == field
        ));
        assert!(matches!(
            file.patch(&mut store, SettingsPatch::Theme(ThemePreference::Dark)),
            Err(Error::InvalidSettingsFile(key)) if key == field
        ));
        assert_eq!(fs::read_to_string(file.path()).unwrap(), contents);
    }
}

#[cfg(unix)]
#[test]
fn existing_non_unicode_cache_directory_round_trips() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let (_root, paths, file) = profile();
    let directory = paths.cache_dir().join(OsStr::from_bytes(b"cache-\xff"));
    let mut store = Storage::open_default(&paths).unwrap();
    store
        .save_settings(&Settings {
            cache_directory: Some(directory.clone()),
            ..Settings::default()
        })
        .unwrap();
    assert_eq!(
        file.load_or_migrate(&mut store)
            .unwrap()
            .cache_directory
            .as_ref(),
        Some(&directory)
    );
    assert!(
        fs::read_to_string(file.path())
            .unwrap()
            .contains("native_hex")
    );
    let patched = file
        .patch(&mut store, SettingsPatch::PrefetchNextEpisode(false))
        .unwrap();
    assert_eq!(patched.cache_directory, Some(directory));
    let restored = file.load_or_migrate(&mut store).unwrap();
    assert_eq!(restored, patched);
}

#[test]
fn patches_read_manual_edits_but_only_requested_fields_apply_to_runtime() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    let mut runtime = file.load_or_migrate(&mut store).unwrap();
    fs::write(
        file.path(),
        r#"# Personal file
network = { max_connections = 51, future_network_setting = "local" }

[cache]
limit = 2147483648 # An editor changed this

[playback]
player = 'vlc' # Keep this reference
language = "en"
future_setting = true

[tooling]
enabled = true
"#,
    )
    .unwrap();
    let patch = SettingsPatch::DefaultPlayer(PlayerChoice::Explicit(PlayerPreference::Mpv));
    let disk = file.patch(&mut store, patch.clone()).unwrap();
    patch.apply(&mut runtime);
    assert_eq!(runtime.default_player, disk.default_player);
    assert_eq!(runtime.cache_limit, CacheLimit::Auto);
    assert_eq!(runtime.preferred_language, None);
    assert_eq!(disk.cache_limit, CacheLimit::Fixed(2147483648));
    assert_eq!(disk.preferred_language.as_deref(), Some("en"));
    assert_eq!(disk.network.max_connections, 51);
    let written = fs::read_to_string(file.path()).unwrap();
    for line in [
        "# Personal file",
        "limit = 2147483648 # An editor changed this",
        "player = \"mpv\" # Keep this reference",
        "future_setting = true",
        "future_network_setting = \"local\"",
        "[tooling]",
    ] {
        assert!(written.contains(line), "{}", line);
    }
    let disk = file
        .patch(
            &mut store,
            SettingsPatch::ResetSection(SettingsSection::Network),
        )
        .unwrap();
    assert_eq!(disk.network, runtime.network);
    assert_eq!(disk.cache_limit, CacheLimit::Fixed(2147483648));
    assert!(
        fs::read_to_string(file.path())
            .unwrap()
            .contains("future_network_setting = \"local\"")
    );
    assert_eq!(file.load_or_migrate(&mut store).unwrap(), disk);
}

#[test]
fn app_state_survives_toml_recovery_and_does_not_depend_on_legacy_config() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    assert_eq!(Storage::startup_main_window_size(&paths).unwrap(), None);
    let main_size = WindowSize {
        width: 1040.5,
        height: 680.0,
    };
    store
        .patch_app_state(AppStatePatch::MainWindowSize(main_size))
        .unwrap();
    assert!(
        store
            .patch_app_state(AppStatePatch::MainWindowSize(WindowSize {
                height: 0.0,
                ..main_size
            }))
            .is_err()
    );
    let bounds = WindowBounds {
        x: -840.0,
        y: 12.5,
        width: 750.0,
        height: 600.0,
    };
    store
        .patch_app_state(AppStatePatch::SettingsWindowBounds(Some(bounds)))
        .unwrap();
    store
        .patch_app_state(AppStatePatch::SidebarCollapsed(true))
        .unwrap();
    store
        .patch_app_state(AppStatePatch::SettingsSection(SettingsSection::Network))
        .unwrap();
    assert!(
        store
            .patch_app_state(AppStatePatch::SettingsWindowBounds(Some(WindowBounds {
                width: f32::INFINITY,
                ..bounds
            })))
            .is_err()
    );
    let embedded = kadr_storage::EmbeddedPreferences {
        volume: 45,
        muted: true,
        speed: 125,
        caption_scale: 150,
        scale: 1,
    };
    store
        .patch_app_state(AppStatePatch::EmbeddedControls(embedded))
        .unwrap();
    store
        .patch_app_state(AppStatePatch::EmbeddedScale(embedded.scale))
        .unwrap();
    fs::write(file.path(), b"broken TOML").unwrap();
    file.reset(&mut store).unwrap();
    drop(store);

    assert_eq!(
        Storage::startup_main_window_size(&paths).unwrap(),
        Some(main_size)
    );
    let store = Storage::open_default(&paths).unwrap();
    assert_eq!(
        store.load_app_state().unwrap(),
        AppState {
            sidebar_collapsed: true,
            main_window_size: Some(main_size),
            settings_window_bounds: Some(bounds),
            settings_section: SettingsSection::Network,
            embedded,
        }
    );
    assert!(store.load_settings().unwrap().sidebar_collapsed);
    assert!(
        !fs::read_to_string(file.path())
            .unwrap()
            .contains("settings_window")
    );
}

#[test]
fn syntax_encoding_and_validation_errors_require_explicit_recovery() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    for bytes in [
        &b"[playback\nplayer = 'vlc'"[..],
        b"\xff\xfe",
        b"[playback]\nresolution = 0",
        b"[network]\nupload = 0",
        b"[network]\nmax_connections = 4097",
        b"[cache]\nlimit = 1048575",
        b"[cache]\ndirectory = 'relative'",
        b"[playback]\nsubtitles = 'invalid'",
    ] {
        fs::write(file.path(), bytes).unwrap();
        assert!(matches!(
            file.load_or_migrate(&mut store),
            Err(Error::InvalidSettingsFile(_))
        ));
        assert!(matches!(
            file.patch(&mut store, SettingsPatch::MaxConnections(24)),
            Err(Error::InvalidSettingsFile(_))
        ));
        assert_eq!(fs::read(file.path()).unwrap(), bytes);
    }
    let recovered = file.reset(&mut store).unwrap();
    assert_eq!(recovered, UserSettings::default());
    assert!(recovered.catalog_enabled);
    assert!(!recovered.network.torrents_enabled);
    assert_eq!(file.load_or_migrate(&mut store).unwrap(), recovered);
}

#[test]
fn bad_update_leaves_valid_settings_intact() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    let patch = SettingsPatch::CacheDirectory(Some(PathBuf::from("cache")));
    assert!(matches!(
        file.patch(&mut store, patch.clone()),
        Err(Error::InvalidInput(_))
    ));
    assert!(!file.path().exists());
    file.load_or_migrate(&mut store).unwrap();
    let original = fs::read(file.path()).unwrap();
    assert!(matches!(
        file.patch(&mut store, patch),
        Err(Error::InvalidInput(_))
    ));
    assert_eq!(fs::read(file.path()).unwrap(), original);
}

#[test]
fn patch_many_preserves_the_document_on_failure_and_merges_on_success() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    let original = "\
[playback]
player = 'vlc' # from editor
[appearance]
theme = 'system' # theme comment
other = true
[extensions]
flag = true
";
    fs::write(file.path(), original).unwrap();

    assert!(matches!(
        file.patch_many(
            &mut store,
            &[
                SettingsPatch::CatalogEnabled(false),
                SettingsPatch::Theme(ThemePreference::Dark),
                SettingsPatch::MaxConnections(0)
            ],
        ),
        Err(Error::InvalidInput(_))
    ));
    assert_eq!(fs::read_to_string(file.path()).unwrap(), original);

    let saved = file
        .patch_many(
            &mut store,
            &[
                SettingsPatch::CatalogEnabled(false),
                SettingsPatch::Theme(ThemePreference::Dark),
                SettingsPatch::MaxConnections(12),
            ],
        )
        .unwrap();
    assert!(!saved.catalog_enabled);
    assert_eq!(saved.theme, ThemePreference::Dark);
    assert_eq!(saved.network.max_connections, 12);
    assert_eq!(
        saved.default_player,
        PlayerChoice::Explicit(PlayerPreference::Vlc)
    );
    let contents = fs::read_to_string(file.path()).unwrap();
    assert!(contents.contains("player = 'vlc' # from editor"));
    assert!(contents.contains("theme = \"dark\" # theme comment\nother = true"));
    assert!(contents.contains("flag = true"));
}

#[test]
fn concurrent_app_patches_keep_both_fields() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    file.load_or_migrate(&mut store).unwrap();
    let start = Barrier::new(2);
    std::thread::scope(|scope| {
        for patch in [
            SettingsPatch::Subtitles(SubtitlePreference::Off),
            SettingsPatch::PrefetchNextEpisode(false),
        ] {
            let paths = &paths;
            let file = &file;
            let start = &start;
            scope.spawn(move || {
                let mut store = Storage::open_default(paths).unwrap();
                start.wait();
                file.patch(&mut store, patch).unwrap();
            });
        }
    });
    let settings = file.load_or_migrate(&mut store).unwrap();
    assert_eq!(settings.subtitles, SubtitlePreference::Off);
    assert!(!settings.prefetch_next_episode);
}

#[test]
fn a_failed_file_creation_keeps_legacy_values_available_for_retry() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    store.save_settings(&Settings::default()).unwrap();
    Connection::open(paths.database_path())
        .unwrap()
        .execute("UPDATE settings SET player = 'browser'", [])
        .unwrap();
    fs::remove_dir(paths.config_dir()).unwrap();
    fs::write(paths.config_dir(), "obstacle").unwrap();
    assert!(matches!(file.load_or_migrate(&mut store), Err(Error::Io)));
    fs::remove_file(paths.config_dir()).unwrap();
    let settings = file.load_or_migrate(&mut store).unwrap();
    assert_eq!(
        settings.default_player,
        PlayerChoice::Explicit(PlayerPreference::Kadr)
    );
    assert!(
        fs::read_to_string(file.path())
            .unwrap()
            .contains(r#"player = "kadr""#)
    );
}

#[test]
fn legacy_browser_setting_loads_the_built_in_player() {
    let (_root, paths, file) = profile();
    let mut store = Storage::open_default(&paths).unwrap();
    let existing = "[playback]\nplayer = 'browser'\nresolution = 720\n";
    fs::write(file.path(), existing).unwrap();

    let settings = file.load_or_migrate(&mut store).unwrap();
    assert_eq!(
        settings.default_player,
        PlayerChoice::Explicit(PlayerPreference::Kadr)
    );
    assert_eq!(settings.preferred_resolution, Some(720));
    assert_eq!(fs::read_to_string(file.path()).unwrap(), existing);
}

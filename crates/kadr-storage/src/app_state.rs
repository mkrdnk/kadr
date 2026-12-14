use std::time::Duration;

use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};

use crate::{AppPaths, Error, Result, Storage};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsSection {
    #[default]
    Playback,
    Catalog,
    Network,
    Cache,
    Remote,
    About,
}

impl SettingsSection {
    fn key(self) -> &'static str {
        match self {
            Self::Playback => "playback",
            Self::Catalog => "catalog",
            Self::Network => "network",
            Self::Cache => "cache",
            Self::Remote => "remote",
            Self::About => "about",
        }
    }

    fn from_key(key: &str) -> Result<Self> {
        match key {
            "playback" => Ok(Self::Playback),
            "catalog" => Ok(Self::Catalog),
            "network" => Ok(Self::Network),
            "cache" => Ok(Self::Cache),
            "remote" => Ok(Self::Remote),
            "about" => Ok(Self::About),
            _ => Err(Error::CorruptData("settings window section")),
        }
    }
}

/// Coordinates and dimensions are logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl WindowBounds {
    fn validate(self) -> Result<()> {
        if [self.x, self.y, self.width, self.height]
            .into_iter()
            .all(f32::is_finite)
            && self.width > 0.0
            && self.height > 0.0
        {
            Ok(())
        } else {
            Err(Error::InvalidInput("settings window bounds"))
        }
    }
}

/// Window content dimensions in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowSize {
    pub width: f32,
    pub height: f32,
}

impl WindowSize {
    fn is_valid(self) -> bool {
        [self.width, self.height]
            .into_iter()
            .all(|dimension| dimension.is_finite() && dimension > 0.0)
    }

    fn from_columns(width: Option<f32>, height: Option<f32>) -> Result<Option<Self>> {
        match (width, height) {
            (None, None) => Ok(None),
            (Some(width), Some(height)) if (Self { width, height }).is_valid() => {
                Ok(Some(Self { width, height }))
            }
            _ => Err(Error::CorruptData("main window size")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmbeddedPreferences {
    pub volume: u8,
    pub muted: bool,
    pub speed: u16,
    pub caption_scale: u16,
    pub scale: u8,
}

impl Default for EmbeddedPreferences {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
            speed: 100,
            caption_scale: 100,
            scale: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AppState {
    pub sidebar_collapsed: bool,
    pub main_window_size: Option<WindowSize>,
    pub settings_window_bounds: Option<WindowBounds>,
    pub settings_section: SettingsSection,
    pub embedded: EmbeddedPreferences,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AppStatePatch {
    SidebarCollapsed(bool),
    MainWindowSize(WindowSize),
    SettingsWindowBounds(Option<WindowBounds>),
    SettingsSection(SettingsSection),
    EmbeddedControls(EmbeddedPreferences),
    EmbeddedScale(u8),
}

impl Storage {
    /// Reads the size before opening the window, without creating or migrating a profile.
    pub fn startup_main_window_size(paths: &AppPaths) -> Result<Option<WindowSize>> {
        let connection = Connection::open_with_flags(
            paths.database_path(),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.busy_timeout(Duration::ZERO)?;
        let (width, height) = connection.query_row(
            "SELECT main_width, main_height FROM app_state WHERE singleton = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        WindowSize::from_columns(width, height)
    }

    pub fn load_app_state(&self) -> Result<AppState> {
        read_state(&self.connection)
    }

    pub fn patch_app_state(&mut self, patch: AppStatePatch) -> Result<AppState> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match patch {
            AppStatePatch::SidebarCollapsed(collapsed) => {
                // Keep the existing SQLite sidebar slot shared with legacy callers.
                transaction.execute(
                    "UPDATE settings SET sidebar_collapsed = ?1 WHERE singleton = 1",
                    [collapsed],
                )?;
            }
            AppStatePatch::MainWindowSize(size) => {
                if !size.is_valid() {
                    return Err(Error::InvalidInput("main window size"));
                }
                transaction.execute(
                    "UPDATE app_state SET main_width = ?1, main_height = ?2 WHERE singleton = 1",
                    params![size.width, size.height],
                )?;
            }
            AppStatePatch::SettingsWindowBounds(bounds) => {
                if let Some(bounds) = bounds {
                    bounds.validate()?;
                }
                transaction.execute(
                    "UPDATE app_state SET settings_x = ?1, settings_y = ?2,
                          settings_width = ?3, settings_height = ?4 WHERE singleton = 1",
                    params![
                        bounds.map(|b| b.x),
                        bounds.map(|b| b.y),
                        bounds.map(|b| b.width),
                        bounds.map(|b| b.height),
                    ],
                )?;
            }
            AppStatePatch::EmbeddedControls(preferences) => {
                transaction.execute(
                    "UPDATE app_state SET player_volume = ?1, player_muted = ?2,
                        player_speed = ?3, caption_scale = ?4 WHERE singleton = 1",
                    params![
                        preferences.volume,
                        preferences.muted,
                        preferences.speed,
                        preferences.caption_scale
                    ],
                )?;
            }
            AppStatePatch::EmbeddedScale(scale) => {
                transaction.execute(
                    "UPDATE app_state SET player_scale = ?1 WHERE singleton = 1",
                    [scale],
                )?;
            }
            AppStatePatch::SettingsSection(section) => {
                transaction.execute(
                    "UPDATE app_state SET settings_section = ?1 WHERE singleton = 1",
                    [section.key()],
                )?;
            }
        }
        let state = read_state(&transaction)?;
        transaction.commit()?;
        Ok(state)
    }
}

fn read_state(connection: &Connection) -> Result<AppState> {
    let (sidebar, x, y, width, height, section, embedded, main_width, main_height) = connection
        .query_row(
            "SELECT settings.sidebar_collapsed, settings_x, settings_y,
                settings_width, settings_height, settings_section,
                player_volume, player_muted, player_speed, caption_scale, player_scale,
                main_width, main_height
         FROM settings JOIN app_state USING (singleton) WHERE singleton = 1",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<f32>>(1)?,
                    row.get::<_, Option<f32>>(2)?,
                    row.get::<_, Option<f32>>(3)?,
                    row.get::<_, Option<f32>>(4)?,
                    row.get::<_, String>(5)?,
                    EmbeddedPreferences {
                        volume: row.get(6)?,
                        muted: row.get(7)?,
                        speed: row.get(8)?,
                        caption_scale: row.get(9)?,
                        scale: row.get(10)?,
                    },
                    row.get(11)?,
                    row.get(12)?,
                ))
            },
        )?;
    let bounds = match (x, y, width, height) {
        (None, None, None, None) => None,
        (Some(x), Some(y), Some(width), Some(height)) => {
            let bounds = WindowBounds {
                x,
                y,
                width,
                height,
            };
            bounds
                .validate()
                .map_err(|_| Error::CorruptData("settings window bounds"))?;
            Some(bounds)
        }
        _ => return Err(Error::CorruptData("settings window bounds")),
    };
    Ok(AppState {
        sidebar_collapsed: match sidebar {
            0 => false,
            1 => true,
            _ => return Err(Error::CorruptData("sidebar preference")),
        },
        main_window_size: WindowSize::from_columns(main_width, main_height)?,
        settings_window_bounds: bounds,
        settings_section: SettingsSection::from_key(&section)?,
        embedded,
    })
}

pub(crate) fn migrate(connection: &Connection, legacy_profile: bool) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE app_state (
            singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
            settings_file_state TEXT NOT NULL CHECK(settings_file_state IN ('fresh', 'legacy', 'ready')),
            settings_x REAL,
            settings_y REAL,
            settings_width REAL,
            settings_height REAL,
            settings_section TEXT NOT NULL DEFAULT 'playback'
                CHECK(settings_section IN ('playback', 'catalog', 'network', 'cache', 'about')),
            CHECK ((settings_x IS NULL AND settings_y IS NULL
                   AND settings_width IS NULL AND settings_height IS NULL)
                OR (settings_x IS NOT NULL AND settings_y IS NOT NULL
                   AND settings_width IS NOT NULL AND settings_width > 0
                   AND settings_height IS NOT NULL AND settings_height > 0))
        ) STRICT;",
    )?;
    connection.execute(
        "INSERT INTO app_state (singleton, settings_file_state) VALUES (1, ?1)",
        [if legacy_profile { "legacy" } else { "fresh" }],
    )?;
    Ok(())
}

pub(crate) fn mark_legacy_settings(connection: &Connection) -> Result<()> {
    connection.execute(
        "UPDATE app_state SET settings_file_state = 'legacy'
         WHERE singleton = 1 AND settings_file_state = 'fresh'",
        [],
    )?;
    Ok(())
}

pub(crate) fn migrate_embedded_preferences(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "ALTER TABLE app_state ADD COLUMN player_volume INTEGER NOT NULL DEFAULT 100 CHECK(player_volume BETWEEN 0 AND 100);
         ALTER TABLE app_state ADD COLUMN player_muted INTEGER NOT NULL DEFAULT 0 CHECK(player_muted IN (0, 1));
         ALTER TABLE app_state ADD COLUMN player_speed INTEGER NOT NULL DEFAULT 100 CHECK(player_speed BETWEEN 25 AND 400);
         ALTER TABLE app_state ADD COLUMN caption_scale INTEGER NOT NULL DEFAULT 100 CHECK(caption_scale BETWEEN 50 AND 200);
         ALTER TABLE app_state ADD COLUMN player_scale INTEGER NOT NULL DEFAULT 0 CHECK(player_scale BETWEEN 0 AND 2);",
    )?;
    Ok(())
}

pub(crate) fn migrate_remote_section(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "ALTER TABLE app_state RENAME COLUMN settings_section TO previous_section;
         ALTER TABLE app_state ADD COLUMN settings_section TEXT NOT NULL DEFAULT 'playback'
             CHECK(settings_section IN ('playback', 'catalog', 'network', 'cache', 'remote', 'about'));
         UPDATE app_state SET settings_section = previous_section;
         ALTER TABLE app_state DROP COLUMN previous_section;",
    )?;
    Ok(())
}

pub(crate) fn migrate_main_window_size(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "ALTER TABLE app_state ADD COLUMN main_width REAL;
         ALTER TABLE app_state ADD COLUMN main_height REAL
            CHECK ((main_width IS NULL AND main_height IS NULL)
                OR (main_width IS NOT NULL AND main_width > 0
                    AND main_height IS NOT NULL AND main_height > 0));",
    )?;
    Ok(())
}

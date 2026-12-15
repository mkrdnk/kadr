//! Local persistence for kadr. All operations are synchronous.
//!
//! Own a [`Storage`] on a dedicated background worker; never open it or call it
//! from a GPUI render callback. IDs are stable opaque keys, not source URLs or
//! file paths. No network, playback inference, or telemetry is performed here.
//!
//! # Managed downloads (schema v16)
//!
//! [`Storage::enqueue_downloads`] stores exact targets and replay descriptors,
//! preserves batch order, and owns a Trakt snapshot for each referenced title.
//! Unfinished jobs and ready copies have separate uniqueness constraints.
//! Publication, cancellation and removal record delayed filesystem cleanup in
//! the same transaction. The worker performs and acknowledges that cleanup.
//! Clearing playback data leaves managed downloads and their snapshots intact.
//!
//! # Source resolver (schema v10)
//!
//! [`SourcePreferences`] is independent of [`Settings`]. RuTracker defaults to
//! enabled to preserve availability, but the caller must still enforce explicit
//! BitTorrent/catalog permissions. Torznab defaults to no endpoints. Saving a
//! changed preference snapshot clears resolver results in the same transaction;
//! an unchanged save preserves them. Only API-key environment **names** belong
//! in configurations; resolving their values is the network adapter's job.
//!
//! v7 adds strict `source_preferences`, ordered `torznab_configs` and
//! `source_cache` tables. v8 adds independent `commons_enabled`: true on clean
//! installs, false on all pre-v8 upgrades to avoid expanding prior consent.
//! v9 adds `popcorn_enabled`, false on all installations until explicitly enabled.
//! v10 resets that flag: v9 consent covered only fusme.link movies by IMDb ID,
//! not additional mirrors or numbered episodes. The single switch remains off
//! until explicitly re-enabled; subsequent v10 restarts preserve that choice.
//! Other preferences and resolver cache survive this migration unchanged.
//! Commons needs catalog consent, not BitTorrent or credentials.
//! The migration chain remains one transaction,
//! preserving settings/history and refusing newer schemas without changing them.
//! Resolver results live in SQLite, not the media file cache; no media files are
//! moved or created by resolver preference/cache writes.
//!
//! Cache payloads are normalized results encoded outside storage. Cache only
//! successful responses, never network/authentication/decoding failures. Positive
//! results expire after 1800 seconds and successful empty results after 300.
//! Reads/writes remove expired rows; writes enforce a 1 MiB payload limit, 1024
//! rows and 16 MiB total payload bytes with oldest-write eviction. These limits
//! do not bound SQLite file size or securely erase private data from old pages.
//!
//! ```no_run
//! use kadr_storage::{SourcePreferences, Storage, TorznabConfig};
//!
//! fn configure_on_worker(storage: &mut Storage) -> kadr_storage::Result<()> {
//!     let mut preferences = storage.load_source_preferences()?;
//!     preferences.torznab.push(TorznabConfig {
//!         name: "Local indexer".into(),
//!         base_url: "http://127.0.0.1:9117/api/v2".into(),
//!         api_key_env: Some("KADR_TORZNAB_LOCAL_KEY".into()),
//!         enabled: true,
//!     });
//!     storage.save_source_preferences(&preferences)?;
//!     // After successful resolution, encode normalized results outside storage:
//!     let encoded_empty_result = b"[]";
//!     storage.source_cache_put(
//!         "catalog:movie:42", "torznab:local", 1_700_000_000, true, encoded_empty_result,
//!     )?;
//!     let _encoded = storage.source_cache_get(
//!         "catalog:movie:42", "torznab:local", 1_700_000_001,
//!     )?;
//!     Ok(())
//! }
//! ```

mod app_state;
mod downloads;
mod error;
mod models;
mod paths;
mod private_file;
mod resume;
pub mod rutracker_credentials;
mod settings;
mod settings_file;
mod settings_toml;
mod snapshots;
mod source_resolver;
mod storage;
pub mod trakt;
pub mod trakt_credentials;
pub mod usage_policy;
mod user_settings;

pub use app_state::{
    AppState, AppStatePatch, EmbeddedPreferences, SettingsSection, WindowBounds, WindowSize,
};
pub use downloads::{
    DownloadCleanup, DownloadCleanupKind, DownloadCopy, DownloadFailure, DownloadId, DownloadJob,
    DownloadLocation, DownloadProgress, DownloadStatus, NewDownload,
};
pub use error::{Error, Result};
pub use kadr_core::language::Language;
pub use models::{
    CollectionItem, EpisodeKey, LibraryEntry, LibraryItem, MediaId, MediaKind, MediaRecord,
    PlaybackProgress, PlaybackTarget, ProgressOrigin, SavedFile, SourceId, StoredSource,
};
pub use paths::AppPaths;
pub use resume::{ResumeAction, ResumeItem};
pub use settings::{NetworkLimits, PlayerPreference, RateLimit, Settings};
pub use settings_file::SettingsFile;
pub use source_resolver::{SourcePreferences, TorznabConfig};
pub use storage::{SCHEMA_VERSION, Storage};
pub use user_settings::{
    CacheLimit, PlayerChoice, SettingsPatch, SubtitlePreference, ThemePreference, UserSettings,
};

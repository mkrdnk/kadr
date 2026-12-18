//! Worker-only disk cache and interruption-safe, bounded streaming saves.
//!
//! Pass `AppPaths::cache_dir().join("torrents-v1")` to [`CacheManager::open`].
//! Reserve all writable file ranges before creating payload, and retain the
//! lease until every writer/reader/save has stopped. Never save inside this root.
#[cfg(windows)]
#[doc(hidden)]
pub mod windows_fs;

mod cache;
mod fs;
mod payload;
mod save;

pub use cache::{AUTO_HEADROOM_BYTES, CacheLease, CacheManager, CachePolicy, CacheUsage};
pub use payload::FileCoverage;
pub use save::{SaveProgress, save_reader, save_source};

/// Sanitized failures: no underlying OS/source errors, keys, or private paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidInput,
    UnsafePath,
    Busy,
    CorruptIndex,
    QuotaExceeded,
    QuotaCapacity { needed: u64, available: u64 },
    ReservationExceeded,
    OutOfSpace,
    DiskCapacity { needed: u64, available: u64 },
    AlreadyExists,
    Cancelled,
    Source,
    Io,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidInput => "invalid cache or save input",
            Self::UnsafePath => "unsafe filesystem entry",
            Self::Busy => "cache is already owned by another manager",
            Self::CorruptIndex => "cache index is invalid or unsupported",
            Self::QuotaExceeded => "cache quota cannot accommodate active reservations",
            Self::QuotaCapacity { needed, available } => {
                return write!(
                    f,
                    "кэш требует {needed} байт при доступном лимите {available} байт"
                );
            }
            Self::ReservationExceeded => "cache data exceeds its reservation; stop the writer",
            Self::OutOfSpace => "insufficient free disk space",
            Self::DiskCapacity { needed, available } => {
                return write!(
                    f,
                    "на диске требуется {needed} байт при доступных {available} байтах"
                );
            }
            Self::AlreadyExists => "save destination already exists",
            Self::Cancelled => "save cancelled",
            Self::Source => "source read failed or violated its byte contract",
            Self::Io => "cache or save filesystem operation failed",
        })
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

fn io_error(error: std::io::Error) -> Error {
    match error.raw_os_error() {
        #[cfg(unix)]
        Some(code) if code == rustix::io::Errno::NOSPC.raw_os_error() => Error::OutOfSpace,
        #[cfg(unix)]
        Some(code) if code == rustix::io::Errno::DQUOT.raw_os_error() => Error::OutOfSpace,
        _ if error.kind() == std::io::ErrorKind::StorageFull => Error::OutOfSpace,
        _ if error.kind() == std::io::ErrorKind::AlreadyExists => Error::AlreadyExists,
        _ => Error::Io,
    }
}

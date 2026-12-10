//! Pure domain models. No network, filesystem access, UI, or player implementation.
#![forbid(unsafe_code)]

pub mod catalog;
pub mod proxy;
pub mod session;
pub mod source;
pub mod sources;
pub mod torrent;

pub use kadr_i18n::{language, localized_format};

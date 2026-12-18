//! P0 loopback HTTP Range and external-player spikes, not a torrent engine.
//!
//! The URL is a private bearer capability: do not log it or the source's path.
//! Sources must keep a stable length and byte contents for the entire session.

mod download;
mod range;
mod remote;
mod server;
mod source;

/// External-player P0 adapters for desktop platforms.
#[cfg(any(unix, windows))]
pub mod players;

#[cfg(any(unix, windows))]
pub mod embedded;

pub use download::HttpDownload;
pub use remote::{RemoteSource, ResumableHttp};
pub use server::{Server, ServerOptions};
pub use source::{ByteSource, LocalFile, ReadFuture};

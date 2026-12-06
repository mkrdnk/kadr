//! Display-only views and actions for the managed download queue.

use std::path::PathBuf;

pub use kadr_storage::{DownloadFailure, DownloadId};

use crate::{LibraryEpisode, catalog::Media};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Downloads {
    pub titles: Vec<DownloadTitle>,
    pub directory: PathBuf,
    pub default_directory: PathBuf,
    pub data_directory: PathBuf,
    /// Logical bytes of accessible copies and verified partial video data.
    /// Filesystem metadata and redundant working data are excluded.
    pub used_bytes: u64,
    pub free_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadTitle {
    pub media: Media,
    pub items: Vec<DownloadItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadItem {
    pub id: DownloadId,
    pub episode: Option<LibraryEpisode>,
    pub state: DownloadState,
    pub verified_bytes: u64,
    pub total_bytes: Option<u64>,
    pub quality: Option<String>,
    pub language: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadState {
    Queued,
    Downloading,
    Paused,
    /// The job remains queued and becomes eligible when its original volume returns.
    WaitingForDestination,
    Failed(DownloadFailure),
    Ready,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadTarget {
    Film(String),
    Episode {
        media_id: String,
        season: u16,
        episode: u16,
    },
    Season {
        media_id: String,
        season: u16,
    },
}

/// The exact ready copies shown in a bulk deletion confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadRemoval {
    pub films: usize,
    pub episodes: usize,
    pub bytes: u64,
    pub(crate) ids: Vec<DownloadId>,
}

impl DownloadRemoval {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

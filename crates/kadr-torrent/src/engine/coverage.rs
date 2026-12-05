use std::{fmt, ops::Range, path::PathBuf};

use anyhow::{Result, anyhow, bail};

use crate::TorrentFile;

// Match the fixed lookahead of a stationary librqbit 9.1 FileStream. A
// buffering stream must never read or seek, since either moves the window.
pub(super) const STARTUP_BYTES: u64 = 32 * 1024 * 1024;

/// A complete run of v1 pieces, including bytes in neighboring files and
/// padding. Absolute torrent offsets are half-open, with the final piece
/// clipped to the actual torrent length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PieceCoverage {
    pub torrent_range: Range<u64>,
    pub files: Vec<CoveredFile>,
}

impl PieceCoverage {
    /// Bytes in this coverage that can be written to payload files. Filesystem
    /// block rounding and a union with earlier reservations belong to the cache.
    pub fn payload_bytes(&self) -> u64 {
        self.files
            .iter()
            .filter(|file| !file.padding)
            .map(|file| file.file_range.end - file.file_range.start)
            .sum()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct CoveredFile {
    pub file_id: usize,
    /// Relative to the torrent's `payload` subdirectory.
    pub relative_filename: PathBuf,
    pub length: u64,
    /// Half-open offsets in the file. The end may be far past the number of
    /// bytes written when this range is a sparse tail of a neighboring file.
    pub file_range: Range<u64>,
    pub padding: bool,
}

impl fmt::Debug for CoveredFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoveredFile")
            .field("file_id", &self.file_id)
            .field("length", &self.length)
            .field("file_range", &self.file_range)
            .field("padding", &self.padding)
            .finish_non_exhaustive()
    }
}

pub(super) struct LayoutFile {
    pub file: TorrentFile,
    pub offset: u64,
    pub padding: bool,
}

pub(super) struct Layout {
    pub info_hash: String,
    pub files: Vec<LayoutFile>,
    pub total_bytes: u64,
    pub piece_bytes: u64,
}

impl Layout {
    pub fn selected(&self, file_id: usize) -> Result<&LayoutFile> {
        let file = self
            .files
            .get(file_id)
            .ok_or_else(|| anyhow!("invalid selected file"))?;
        if file.padding {
            bail!("cannot select a torrent padding file");
        }
        Ok(file)
    }

    pub fn piece_aligned_range(&self, file: &LayoutFile, prefix_limit: u64) -> Range<u64> {
        let len = file.file.len.min(prefix_limit);
        if len == 0 {
            return file.offset..file.offset;
        }
        let start = file.offset / self.piece_bytes * self.piece_bytes;
        let end = (file.offset + len).div_ceil(self.piece_bytes) * self.piece_bytes;
        start..end.min(self.total_bytes)
    }

    pub fn piece_indices(&self, range: Range<u64>) -> Range<usize> {
        let start = (range.start / self.piece_bytes) as usize;
        let end = if range.is_empty() {
            start
        } else {
            range.end.div_ceil(self.piece_bytes) as usize
        };
        start..end
    }

    pub fn coverage(&self, file_id: usize, prefix_limit: u64) -> Result<PieceCoverage> {
        let selected = self.selected(file_id)?;
        let torrent_range = self.piece_aligned_range(selected, prefix_limit);
        let first = self
            .files
            .partition_point(|file| file.offset + file.file.len <= torrent_range.start);
        let mut files = Vec::new();
        for file in &self.files[first..] {
            if file.offset >= torrent_range.end {
                break;
            }
            let start = torrent_range.start.max(file.offset);
            let end = torrent_range.end.min(file.offset + file.file.len);
            if start < end {
                files.push(CoveredFile {
                    file_id: file.file.id,
                    relative_filename: file.file.relative_filename.clone(),
                    length: file.file.len,
                    file_range: start - file.offset..end - file.offset,
                    padding: file.padding,
                });
            }
        }
        Ok(PieceCoverage {
            torrent_range,
            files,
        })
    }
}

use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Component, Path, PathBuf},
};

use cap_std::fs::Dir;
#[cfg(unix)]
use rustix::fs::{OFlags, SeekFrom};
use serde::{Deserialize, Serialize};

use crate::{Error, Result, fs, io_error};

/// Byte intervals the writer may populate, relative to a file within the lease.
/// The logical file length may be established sparsely before any writes.
#[derive(Clone, PartialEq, Eq)]
pub struct FileCoverage {
    pub path: PathBuf,
    pub length: u64,
    pub ranges: Vec<Range<u64>>,
}

impl std::fmt::Debug for FileCoverage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileCoverage")
            .field("path", &"[redacted]")
            .field("length", &self.length)
            .field("ranges", &self.ranges)
            .finish()
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Coverage(BTreeMap<PathBuf, Payload>);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    length: u64,
    ranges: Vec<Range<u64>>,
    // Physical bytes present at migration from a whole-torrent reservation.
    // Previously downloaded data outside new coverage stays readable, but
    // this allowance does not authorize further writes outside the ranges.
    #[serde(default, skip_serializing_if = "is_zero")]
    retained: u64,
}

fn is_zero(bytes: &u64) -> bool {
    *bytes == 0
}

#[derive(Default)]
pub(crate) struct Accounting {
    pub(crate) reserved: u128,
    pub(crate) charged: u128,
    pub(crate) actual: u128,
    pub(crate) occupied: u128,
    pub(crate) outstanding: u128,
    pub(crate) overrun: bool,
}

impl Coverage {
    pub(crate) fn retain(&mut self, path: &Path, length: u64, allocated: u64) -> Result<()> {
        if length == 0 && allocated == 0 {
            return Ok(());
        }
        if !valid_path(path) {
            return Err(Error::InvalidInput);
        }
        self.0.insert(
            path.to_owned(),
            Payload {
                length,
                ranges: Vec::new(),
                retained: allocated,
            },
        );
        Ok(())
    }

    pub(crate) fn extend(&mut self, files: &[FileCoverage]) -> Result<()> {
        if files.is_empty() {
            return Err(Error::InvalidInput);
        }
        for file in files {
            if !valid_path(&file.path)
                || file.length > i64::MAX as u64
                || file
                    .ranges
                    .iter()
                    .any(|range| range.start >= range.end || range.end > file.length)
            {
                return Err(Error::InvalidInput);
            }
            let payload = self.0.entry(file.path.clone()).or_insert_with(|| Payload {
                length: file.length,
                ranges: Vec::new(),
                retained: 0,
            });
            // A legacy file's observed EOF is only a lower bound on its
            // metadata length until the first writable interval is declared.
            if payload.ranges.is_empty() && payload.length <= file.length {
                payload.length = file.length;
            }
            if payload.length != file.length {
                return Err(Error::InvalidInput);
            }
            payload.ranges.extend(file.ranges.iter().cloned());
            merge_ranges(&mut payload.ranges);
        }
        if !self.valid() {
            return Err(Error::InvalidInput);
        }
        Ok(())
    }

    pub(crate) fn valid(&self) -> bool {
        self.0.iter().all(|(path, payload)| {
            valid_path(path)
                && payload.length <= i64::MAX as u64
                && payload
                    .ranges
                    .iter()
                    .all(|range| range.start < range.end && range.end <= payload.length)
                && payload
                    .ranges
                    .windows(2)
                    .all(|pair| pair[0].end < pair[1].start)
                && !path
                    .ancestors()
                    .skip(1)
                    .any(|parent| self.0.contains_key(parent))
        })
    }

    pub(crate) fn logical_bytes(&self) -> u128 {
        self.0
            .values()
            .map(|payload| u128::from(range_bytes(&payload.ranges)))
            .sum()
    }

    pub(crate) fn account(
        &self,
        dir: Option<&Dir>,
        device: fs::Device,
        block_size: u64,
    ) -> Result<Accounting> {
        let reserved = self.logical_bytes();
        let mut accounting = Accounting {
            reserved,
            charged: reserved,
            ..Accounting::default()
        };
        let mut planned: BTreeMap<_, _> = self
            .0
            .iter()
            .map(|(path, payload)| (path.as_path(), block_ranges(&payload.ranges, block_size)))
            .collect();
        if let Some(dir) = dir {
            fs::visit_files(
                dir,
                device,
                &mut PathBuf::new(),
                &mut |path, parent, name, length, allocated| {
                    accounting.actual += u128::from(length);
                    accounting.occupied += u128::from(allocated);
                    let Some(payload) = self.0.get(path) else {
                        // librqbit opens empty files even when their first piece
                        // has not been reserved. Actual writes need coverage.
                        accounting.overrun |= length != 0 || allocated != 0;
                        return Ok(());
                    };
                    let blocks = planned.remove(path).unwrap_or_default();
                    if length > payload.length {
                        accounting.overrun = true;
                    }
                    let physical = range_bytes(&blocks);
                    let (outside, retained) =
                        payload.outside(parent, name, length, allocated, &blocks, block_size)?;
                    accounting.overrun |= outside > payload.retained
                        || allocated > physical.saturating_add(payload.retained);
                    let credit = allocated.saturating_sub(outside).min(physical);
                    accounting.outstanding += u128::from(physical - credit);
                    accounting.charged += u128::from(retained);
                    Ok(())
                },
            )?;
        }
        accounting.outstanding += planned
            .values()
            .map(|blocks| u128::from(range_bytes(blocks)))
            .sum::<u128>();
        Ok(accounting)
    }
}

impl Payload {
    fn outside(
        &self,
        dir: &Dir,
        name: &Path,
        length: u64,
        allocated: u64,
        blocks: &[Range<u64>],
        block_size: u64,
    ) -> Result<(u64, u64)> {
        if allocated == 0
            || matches!(self.ranges.as_slice(), [range] if range.start == 0 && range.end >= length)
                && matches!(blocks, [range] if range.end >= allocated)
        {
            return Ok((0, 0));
        }

        // A filesystem may implement SEEK_DATA/HOLE by reporting the entire
        // file as data, and unwritten allocations can look like holes. Use a
        // sparse map only where its block count agrees with the stat snapshot.
        let extents = data_ranges(dir, name, length)?;
        if let Some(extents) = extents {
            let extent_blocks = block_ranges(&extents, block_size);
            if range_bytes(&extent_blocks) == allocated {
                let outside = bytes_outside(&extent_blocks, blocks);
                let retained = bytes_outside(&extents, &self.ranges).min(self.retained);
                return Ok((outside, retained));
            }
        }

        // On filesystems without reliable extent reporting, never credit
        // allocations that might be retained bytes from a legacy writer.
        // For fresh entries the writer owns only the acknowledged ranges.
        let outside = self.retained.min(allocated);
        let extent = 0..length;
        let retained = outside.min(bytes_outside(std::slice::from_ref(&extent), &self.ranges));
        Ok((outside, retained))
    }
}

fn valid_path(path: &Path) -> bool {
    let Some(value) = path.to_str() else {
        return false;
    };
    !value.is_empty()
        && !value.contains('\0')
        && value
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn merge_ranges(ranges: &mut Vec<Range<u64>>) {
    ranges.sort_unstable_by_key(|range| range.start);
    let mut count = 0;
    for i in 0..ranges.len() {
        if count != 0 && ranges[i].start <= ranges[count - 1].end {
            ranges[count - 1].end = ranges[count - 1].end.max(ranges[i].end);
        } else {
            ranges.swap(count, i);
            count += 1;
        }
    }
    ranges.truncate(count);
}

fn range_bytes(ranges: &[Range<u64>]) -> u64 {
    ranges.iter().map(|range| range.end - range.start).sum()
}

fn block_ranges(ranges: &[Range<u64>], block_size: u64) -> Vec<Range<u64>> {
    let mut blocks: Vec<_> = ranges
        .iter()
        .map(|range| {
            (range.start / block_size * block_size)
                ..range.end.div_ceil(block_size).saturating_mul(block_size)
        })
        .collect();
    merge_ranges(&mut blocks);
    blocks
}

fn bytes_outside(extents: &[Range<u64>], coverage: &[Range<u64>]) -> u64 {
    let mut ranges = coverage.iter().peekable();
    let mut overlap = 0;
    for extent in extents {
        while let Some(range) = ranges.peek() {
            if range.start >= extent.end {
                break;
            }
            overlap += extent
                .end
                .min(range.end)
                .saturating_sub(extent.start.max(range.start));
            if range.end > extent.end {
                break;
            }
            ranges.next();
        }
    }
    range_bytes(extents) - overlap
}

#[cfg(unix)]
fn data_ranges(dir: &Dir, name: &Path, length: u64) -> Result<Option<Vec<Range<u64>>>> {
    let file = rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|error| io_error(error.into()))?;
    let mut ranges = Vec::new();
    let mut offset = 0;
    while offset < length {
        let start = match rustix::fs::seek(&file, SeekFrom::Data(offset)) {
            Ok(start) if start >= offset && start < length => start,
            Ok(start) if start >= length => break,
            Err(rustix::io::Errno::NXIO) => break,
            _ => return Ok(None),
        };
        let end = match rustix::fs::seek(&file, SeekFrom::Hole(start)) {
            Ok(end) if end > start => end.min(length),
            _ => return Ok(None),
        };
        ranges.push(start..end);
        offset = end;
    }
    Ok(Some(ranges))
}

#[cfg(windows)]
fn data_ranges(_: &Dir, _: &Path, _: u64) -> Result<Option<Vec<Range<u64>>>> {
    Ok(None)
}

use std::{
    collections::BTreeMap,
    fmt,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, TryLockError},
};

use cap_std::fs::Dir;
use serde::{Deserialize, Serialize};

use crate::payload::{Accounting, Coverage, FileCoverage};
use crate::{Error, Result, fs, io_error};

const INDEX: &str = "index.json";
const PENDING: &str = "index.pending";
const MAX_INDEX: u64 = 16 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    reserved: u64,
    used: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    coverage: Option<Coverage>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    version: u32,
    clock: u64,
    entries: BTreeMap<String, Entry>,
}

impl Index {
    fn tick(&mut self) -> Result<u64> {
        self.clock = self.clock.checked_add(1).ok_or(Error::CorruptIndex)?;
        Ok(self.clock)
    }
}

struct State {
    root: Dir,
    data: Dir,
    // The lock is retained by leases, even after CacheManager is dropped.
    _lock: File,
    index: Index,
    active: BTreeMap<String, u64>,
    policy: CachePolicy,
    device: rustix::fs::Dev,
    block_size: u64,
    failed: bool,
    #[cfg(test)]
    free_override: Option<u64>,
}

impl State {
    fn commit(&mut self, index: Index) -> Result<()> {
        let bytes = serde_json::to_vec(&index).map_err(|_| Error::CorruptIndex)?;
        if bytes.len() as u64 > MAX_INDEX {
            return Err(Error::CorruptIndex);
        }
        let result = (|| {
            let mut pending = fs::new_file(&self.root, PENDING)?;
            pending.write_all(&bytes).map_err(io_error)?;
            pending.sync_all().map_err(io_error)?;
            self.root
                .rename(PENDING, &self.root, INDEX)
                .map_err(io_error)?;
            fs::sync_dir(&self.root)?;
            Ok(())
        })();
        if result.is_err() {
            // A failed fsync/rename has an ambiguous persistence outcome.
            // Fail closed until reopen, never reserve from stale accounting.
            self.failed = true;
        } else {
            self.index = index;
        }
        result
    }

    fn directory(&self, key: &str) -> Result<Option<Dir>> {
        if fs::exists(&self.data, key)? {
            Ok(Some(fs::open_dir(&self.data, Path::new(key))?))
        } else {
            // Crash before directory creation or after eviction.
            Ok(None)
        }
    }

    fn account_entry(&self, key: &str, entry: &Entry) -> Result<Accounting> {
        let dir = self.directory(key)?;
        if let Some(coverage) = &entry.coverage {
            return coverage.account(dir.as_ref(), self.device, self.block_size);
        }
        let mut accounting = Accounting {
            reserved: u128::from(entry.reserved),
            ..Accounting::default()
        };
        let mut credit = 0u128;
        if let Some(dir) = dir {
            fs::visit_files(
                &dir,
                self.device,
                &mut PathBuf::new(),
                &mut |_, _, _, length, allocated| {
                    accounting.actual += u128::from(length);
                    accounting.occupied += u128::from(allocated);
                    // Padding in one legacy file cannot fund another file.
                    credit += u128::from(allocated.min(length));
                    Ok(())
                },
            )?;
        }
        accounting.charged = accounting.reserved.max(accounting.actual);
        accounting.outstanding = accounting.reserved.saturating_sub(credit);
        accounting.overrun = accounting.actual > accounting.reserved;
        Ok(accounting)
    }

    fn accounting(&self) -> Result<BTreeMap<String, Accounting>> {
        for entry in self.data.entries().map_err(io_error)? {
            let name = entry.map_err(io_error)?.file_name();
            if !name
                .to_str()
                .is_some_and(|key| self.index.entries.contains_key(key))
            {
                // Never adopt or remove an unindexed directory.
                return Err(Error::CorruptIndex);
            }
        }
        self.index
            .entries
            .iter()
            .map(|(key, entry)| Ok((key.clone(), self.account_entry(key, entry)?)))
            .collect()
    }

    fn usage(&self) -> Result<CacheUsage> {
        let accounting = self.accounting()?;
        Ok(CacheUsage {
            policy: self.policy,
            limit_bytes: self.policy.limit().unwrap_or(u64::MAX),
            reserved_bytes: narrow(accounting.values().map(|entry| entry.reserved).sum()),
            actual_bytes: narrow(accounting.values().map(|entry| entry.actual).sum()),
            occupied_bytes: narrow(accounting.values().map(|entry| entry.occupied).sum()),
            outstanding_bytes: narrow(accounting.values().map(|entry| entry.outstanding).sum()),
            available_bytes: self.available_at(&self.root)?,
            active_entries: self.active.len() as u64,
            active_leases: self.active.values().copied().sum(),
        })
    }

    fn evict(&mut self, key: &str) -> Result<()> {
        if self.active.contains_key(key) {
            return Err(Error::QuotaExceeded);
        }
        fs::remove_tree(&self.data, Path::new(key))?;
        fs::sync_dir(&self.data)?;
        let mut index = self.index.clone();
        index.entries.remove(key);
        self.commit(index)
    }

    fn inactive_lru(&self, except: Option<&str>) -> Vec<String> {
        let mut entries: Vec<_> = self
            .index
            .entries
            .iter()
            .filter(|(key, _)| !self.active.contains_key(*key) && Some(key.as_str()) != except)
            .map(|(key, entry)| (entry.used, key.clone()))
            .collect();
        entries.sort();
        entries.into_iter().map(|(_, key)| key).collect()
    }

    /// Compute the reclaimable budget before deleting anything. Use the real
    /// free-space reading again after each eviction, since blocks might be
    /// referenced by snapshots or reclaimed later by the filesystem.
    fn fit(
        &mut self,
        policy: CachePolicy,
        accounting: &BTreeMap<String, Accounting>,
        protected: Option<&str>,
        mode: FitMode,
    ) -> Result<()> {
        let limit = policy.limit();
        let mut budget = Budget::default();
        for entry in accounting.values() {
            budget.charged += entry.charged;
            budget.outstanding += entry.outstanding;
        }
        // Read after the allocation snapshots. Writes that happened since a
        // snapshot can only make this budget more conservative.
        let mut free = if mode == FitMode::QuotaOnly {
            None
        } else {
            Some(u128::from(self.available_at(&self.root)?))
        };
        let result = budget.check(policy, free);
        if result.is_ok() || mode == FitMode::NoEviction {
            return result;
        }

        let candidates = self.inactive_lru(protected);
        let mut best = budget;
        let mut max_free = free;
        for key in &candidates {
            let entry = &accounting[key];
            best.remove(entry);
            if let Some(bytes) = &mut max_free {
                *bytes += entry.occupied;
            }
        }
        best.check(policy, max_free)?;

        for key in candidates {
            let entry = &accounting[&key];
            // With physical pressure, an empty entry with no outstanding
            // writes cannot help. Preserve it until there is quota pressure.
            if entry.occupied == 0
                && entry.outstanding == 0
                && limit.is_none_or(|limit| budget.charged <= u128::from(limit))
            {
                continue;
            }
            self.evict(&key)?;
            budget.remove(entry);
            if free.is_some() {
                #[cfg(test)]
                if let Some(bytes) = &mut self.free_override {
                    *bytes = bytes.saturating_add(narrow(entry.occupied));
                }
                free = Some(u128::from(self.available_at(&self.root)?));
            }
            if budget.check(policy, free).is_ok() {
                return Ok(());
            }
        }
        budget.check(policy, free)
    }

    fn prepare_files(&self, key: &str, files: &[FileCoverage]) -> Result<Entry> {
        let mut coverage = match self.index.entries.get(key) {
            Some(Entry {
                coverage: Some(coverage),
                ..
            }) => coverage.clone(),
            Some(_) => {
                if self.active.contains_key(key) {
                    // A legacy writer can still populate the whole torrent.
                    return Err(Error::Busy);
                }
                let mut coverage = Coverage::default();
                if let Some(dir) = self.directory(key)? {
                    fs::visit_files(
                        &dir,
                        self.device,
                        &mut PathBuf::new(),
                        &mut |path, _, _, length, allocated| {
                            coverage.retain(path, length, allocated)
                        },
                    )?;
                }
                coverage
            }
            None => Coverage::default(),
        };
        coverage.extend(files)?;
        let reserved = u64::try_from(coverage.logical_bytes()).map_err(|_| Error::InvalidInput)?;
        Ok(Entry {
            reserved,
            coverage: Some(coverage),
            used: 0,
        })
    }

    fn admit(&mut self, key: &str, entry: &Entry, mode: FitMode) -> Result<()> {
        if let Some(limit) = self.policy.limit()
            && entry.reserved > limit
        {
            return Err(Error::QuotaCapacity {
                needed: entry.reserved,
                available: limit,
            });
        }
        let mut accounting = self.accounting()?;
        if accounting.values().any(|entry| entry.overrun) {
            return Err(Error::ReservationExceeded);
        }
        if self.index.entries.get(key).is_none_or(|current| {
            current.reserved != entry.reserved || current.coverage != entry.coverage
        }) {
            let proposed = self.account_entry(key, entry)?;
            if proposed.overrun {
                return Err(Error::ReservationExceeded);
            }
            accounting.insert(key.to_owned(), proposed);
        }
        self.fit(self.policy, &accounting, Some(key), mode)
    }

    fn record(&mut self, key: &str, mut entry: Entry) -> Result<()> {
        let mut index = self.index.clone();
        entry.used = index.tick()?;
        if entry.coverage.is_some() {
            index.version = 2;
        }
        index.entries.insert(key.to_owned(), entry);
        self.commit(index)
    }

    fn available_at(&self, dir: &Dir) -> Result<u64> {
        #[cfg(test)]
        if let Some(bytes) = self.free_override {
            return Ok(bytes);
        }
        fs::free_space(dir)
    }

    fn save_needed(&self, same_filesystem: bool, bytes: u64) -> Result<u128> {
        let mut needed = u128::from(bytes);
        if same_filesystem {
            let accounting = self.accounting()?;
            if accounting.values().any(|entry| entry.overrun) {
                return Err(Error::ReservationExceeded);
            }
            needed += accounting
                .values()
                .map(|entry| entry.outstanding)
                .sum::<u128>();
        }
        Ok(needed)
    }
}

pub const AUTO_HEADROOM_BYTES: u64 = 10 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachePolicy {
    /// Retain inactive data until the cache volume needs space.
    Auto,
    /// Enforce this logical payload quota in bytes as well as disk capacity.
    Fixed(u64),
}

impl CachePolicy {
    fn limit(self) -> Option<u64> {
        match self {
            Self::Auto => None,
            Self::Fixed(limit) => Some(limit),
        }
    }

    fn headroom(self) -> u64 {
        match self {
            Self::Auto => AUTO_HEADROOM_BYTES,
            Self::Fixed(_) => 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FitMode {
    Evict,
    NoEviction,
    QuotaOnly,
}

#[derive(Clone, Copy, Default)]
struct Budget {
    charged: u128,
    outstanding: u128,
}

impl Budget {
    fn check(self, policy: CachePolicy, free: Option<u128>) -> Result<()> {
        if let Some(limit) = policy.limit()
            && self.charged > u128::from(limit)
        {
            return Err(Error::QuotaCapacity {
                needed: narrow(self.charged),
                available: limit,
            });
        }
        if let Some(free) = free {
            let needed = self.outstanding + u128::from(policy.headroom());
            if needed > free {
                return Err(Error::DiskCapacity {
                    needed: narrow(needed),
                    available: narrow(free),
                });
            }
        }
        Ok(())
    }

    fn remove(&mut self, entry: &Accounting) {
        self.charged -= entry.charged;
        self.outstanding -= entry.outstanding;
    }
}

fn narrow(bytes: u128) -> u64 {
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

fn legacy_error(error: Error) -> Error {
    match error {
        Error::QuotaCapacity { .. } => Error::QuotaExceeded,
        Error::DiskCapacity { .. } => Error::OutOfSpace,
        other => other,
    }
}

/// Synchronous disk manager. Every method, including lease drop, is worker-only.
/// One manager per owned/private root; a second open fails while any lease lives.
pub struct CacheManager {
    state: Arc<Mutex<State>>,
    path: PathBuf,
}

/// An active pin on the entire torrent's data, not just its selected file.
/// Stop the torrent and all readers before dropping. Drop performs blocking I/O.
/// The explicit path/token getters are sensitive and must not be logged.
pub struct CacheLease {
    state: Arc<Mutex<State>>,
    path: PathBuf,
    key: String,
    token: String,
}

/// Cache capacity and occupancy measured on the managed volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheUsage {
    pub policy: CachePolicy,
    /// Manual quota, or `u64::MAX` in Auto. Use `policy` to distinguish modes.
    pub limit_bytes: u64,
    /// Logical writable bytes durably reserved, including ranges already written.
    pub reserved_bytes: u64,
    /// Logical file lengths, including sparse holes. Use `occupied_bytes` for disk use.
    pub actual_bytes: u64,
    /// Physical payload allocation reported by the filesystem.
    pub occupied_bytes: u64,
    /// Remaining allocation needed to honor durable reservations.
    pub outstanding_bytes: u64,
    /// Filesystem bytes available to this user before charging outstanding writes.
    pub available_bytes: u64,
    pub active_entries: u64,
    pub active_leases: u64,
}

impl CacheManager {
    pub fn open(root: PathBuf, limit: u64) -> Result<Self> {
        let manager = Self::open_with_policy(root, CachePolicy::Fixed(limit))?;
        manager.set_limit(limit)?;
        Ok(manager)
    }

    /// Open the cache without evicting data. The selected policy controls
    /// admissions; a settings change can also apply a new policy explicitly.
    pub fn open_with_policy(root: PathBuf, policy: CachePolicy) -> Result<Self> {
        // Store the physical Darwin system prefix too: the external torrent
        // writer receives this path and independently rejects symlink ancestors.
        let root = fs::normalized_path(&root)?;
        let dir = fs::absolute_dir(&root, true)?;
        let metadata = rustix::fs::fstat(&dir).map_err(|error| io_error(error.into()))?;
        if metadata.st_mode & 0o077 != 0 || metadata.st_uid != rustix::process::geteuid().as_raw() {
            return Err(Error::UnsafePath);
        }
        let lock = fs::open_file(&dir, "manager.lock", true)?;
        fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| Error::Busy)?;
        let index = if fs::exists(&dir, INDEX)? {
            let mut file = fs::open_file(&dir, INDEX, false)?;
            if file.metadata().map_err(io_error)?.len() > MAX_INDEX {
                return Err(Error::CorruptIndex);
            }
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).map_err(io_error)?;
            let index: Index = serde_json::from_slice(&bytes).map_err(|_| Error::CorruptIndex)?;
            if !matches!(index.version, 1 | 2)
                || index.clock == u64::MAX
                || index.entries.iter().any(|(key, entry)| {
                    !fs::valid_key(key)
                        || *key != key.to_ascii_lowercase()
                        || entry.used > index.clock
                        || entry.coverage.as_ref().is_some_and(|coverage| {
                            index.version == 1
                                || !coverage.valid()
                                || coverage.logical_bytes() != u128::from(entry.reserved)
                        })
                })
            {
                return Err(Error::CorruptIndex);
            }
            index
        } else {
            Index {
                version: 1,
                clock: 0,
                entries: BTreeMap::new(),
            }
        };
        // Only our fixed pending filename is disposable, and only after the
        // committed index version has been validated. Never clean future formats.
        if fs::exists(&dir, PENDING)? {
            fs::remove_tree(&dir, Path::new(PENDING))?;
        }
        if !fs::exists(&dir, "data")? {
            dir.create_dir("data").map_err(io_error)?;
        }
        let data = fs::open_dir(&dir, Path::new("data"))?;
        let device = fs::device_of(&dir)?;
        if fs::device_of(&data)? != device {
            return Err(Error::UnsafePath);
        }
        let stats = rustix::fs::fstatvfs(&dir).map_err(|error| io_error(error.into()))?;
        let block_size = stats.f_frsize.max(512);
        // APFS can back a sparse write with a whole VM page even when
        // statvfs reports a smaller filesystem block.
        #[cfg(target_os = "macos")]
        let block_size = block_size.max(rustix::param::page_size() as u64);
        let mut state = State {
            root: dir,
            data,
            _lock: lock,
            index,
            active: BTreeMap::new(),
            policy,
            device,
            block_size,
            failed: false,
            #[cfg(test)]
            free_override: None,
        };
        // Validate managed data before modifying the index.
        state.accounting()?;
        if !fs::exists(&state.root, INDEX)? {
            state.commit(state.index.clone())?;
        }
        Ok(Self {
            state: Arc::new(Mutex::new(state)),
            path: root,
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>> {
        let state = self.state.lock().map_err(|_| Error::Io)?;
        if state.failed {
            return Err(Error::Io);
        }
        Ok(state)
    }

    fn try_lock(&self) -> Result<MutexGuard<'_, State>> {
        match self.state.try_lock() {
            Ok(state) if !state.failed => Ok(state),
            Err(TryLockError::WouldBlock) => Err(Error::Busy),
            _ => Err(Error::Io),
        }
    }

    /// Reserve a whole torrent for callers using a raw, whole-torrent writer.
    /// Keys are 1..=128 ASCII alphanumerics, normalized to lowercase.
    pub fn reserve(&self, content_key: &str, total_bytes: u64) -> Result<CacheLease> {
        let key = canonical_key(content_key)?;
        let mut state = self.lock()?;
        if let Some(entry) = state.index.entries.get(&key) {
            if entry.coverage.is_some() {
                if state.active.contains_key(&key) {
                    return Err(Error::Busy);
                }
            } else if entry.reserved != total_bytes {
                return Err(Error::InvalidInput);
            }
        }
        let entry = Entry {
            reserved: total_bytes,
            used: 0,
            coverage: None,
        };
        state
            .admit(&key, &entry, FitMode::Evict)
            .map_err(legacy_error)?;
        self.lease(&mut state, key, entry)
    }

    /// Durably union the writable ranges with earlier reservations for this
    /// key and pin the entire tree. Writers may populate these ranges and set
    /// a sparse file length within the declared bound. They must preserve
    /// existing payload and finish before their last lease is released.
    pub fn reserve_files(&self, content_key: &str, files: &[FileCoverage]) -> Result<CacheLease> {
        let key = canonical_key(content_key)?;
        let mut state = self.lock()?;
        let entry = state.prepare_files(&key, files)?;
        state.admit(&key, &entry, FitMode::Evict)?;
        self.lease(&mut state, key, entry)
    }

    /// Validate speculative work without waiting for the manager lock,
    /// changing the index, creating files, or evicting entries. Filesystem
    /// accounting still performs synchronous I/O.
    pub fn check_files(&self, content_key: &str, files: &[FileCoverage]) -> Result<()> {
        let key = canonical_key(content_key)?;
        let mut state = self.try_lock()?;
        let entry = state.prepare_files(&key, files)?;
        state.admit(&key, &entry, FitMode::NoEviction)
    }

    /// Atomically validate and pin speculative work without eviction.
    /// Returns Busy if another cache operation holds the manager lock.
    pub fn try_reserve_files(
        &self,
        content_key: &str,
        files: &[FileCoverage],
    ) -> Result<CacheLease> {
        let key = canonical_key(content_key)?;
        let mut state = self.try_lock()?;
        let entry = state.prepare_files(&key, files)?;
        state.admit(&key, &entry, FitMode::NoEviction)?;
        self.lease(&mut state, key, entry)
    }

    fn lease(&self, state: &mut State, key: String, entry: Entry) -> Result<CacheLease> {
        let count = state.active.get(&key).copied().unwrap_or(0);
        let count = count.checked_add(1).ok_or(Error::QuotaExceeded)?;
        // Persist before handing the writer any permissions or path.
        state.record(&key, entry)?;
        if !fs::exists(&state.data, &key)? {
            state.data.create_dir(&key).map_err(io_error)?;
            fs::sync_dir(&state.data)?;
        }
        fs::open_dir(&state.data, Path::new(&key))?;
        let path = self.path.join("data").join(&key);
        state.active.insert(key.clone(), count);
        Ok(CacheLease {
            state: self.state.clone(),
            path,
            key,
            token: fs::token(),
        })
    }

    /// Save preflight with the legacy error variants.
    pub fn check_save_space(&self, destination_parent: &Path, total_bytes: u64) -> Result<()> {
        self.check_save_capacity(destination_parent, total_bytes)
            .map_err(legacy_error)
    }

    /// Check the free space for a permanent copy and outstanding cache writes
    /// on the destination volume. The application must serialize saves and
    /// exclude new cache writes beyond existing coverage until the copy completes.
    pub fn check_save_capacity(&self, destination_parent: &Path, total_bytes: u64) -> Result<()> {
        let destination = fs::absolute_dir(destination_parent, false)?;
        let state = self.lock()?;
        let needed =
            state.save_needed(state.device == fs::device_of(&destination)?, total_bytes)?;
        let available = state.available_at(&destination)?;
        if needed > u128::from(available) {
            return Err(Error::DiskCapacity {
                needed: narrow(needed),
                available,
            });
        }
        Ok(())
    }

    pub fn set_limit(&self, limit: u64) -> Result<()> {
        self.set_policy(CachePolicy::Fixed(limit))
            .map_err(legacy_error)
    }

    /// Set a policy. Lowering a Fixed quota may evict inactive entries.
    pub fn set_policy(&self, policy: CachePolicy) -> Result<()> {
        let mut state = self.lock()?;
        if let CachePolicy::Fixed(_) = policy {
            let accounting = state.accounting()?;
            state.fit(policy, &accounting, None, FitMode::QuotaOnly)?;
        }
        state.policy = policy;
        Ok(())
    }

    pub fn usage(&self) -> Result<CacheUsage> {
        self.lock()?.usage()
    }

    /// Only indexed, inactive entries are removed. Saved files are not indexed.
    pub fn clear_inactive(&self) -> Result<CacheUsage> {
        let mut state = self.lock()?;
        for key in state.inactive_lru(None) {
            state.evict(&key)?;
        }
        state.usage()
    }

    pub fn touch(&self, content_key: &str) -> Result<()> {
        if !fs::valid_key(content_key) {
            return Err(Error::InvalidInput);
        }
        let canonical = content_key.to_ascii_lowercase();
        let content_key = canonical.as_str();
        let mut state = self.lock()?;
        let mut index = state.index.clone();
        let used = index.tick()?;
        index
            .entries
            .get_mut(content_key)
            .ok_or(Error::InvalidInput)?
            .used = used;
        state.commit(index)
    }
}

fn canonical_key(key: &str) -> Result<String> {
    if !fs::valid_key(key) {
        return Err(Error::InvalidInput);
    }
    Ok(key.to_ascii_lowercase())
}

impl CacheLease {
    /// Extend a file reservation without releasing this lease's protection.
    /// Returns only after the additional write ranges are durable.
    pub fn grow(&self, files: &[FileCoverage]) -> Result<()> {
        let mut state = self.state.lock().map_err(|_| Error::Io)?;
        if state.failed {
            return Err(Error::Io);
        }
        let entry = state.prepare_files(&self.key, files)?;
        state.admit(&self.key, &entry, FitMode::Evict)?;
        state.record(&self.key, entry)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A random per-lease identifier; never a URL, filename, or content key.
    pub fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for CacheLease {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(count) = state.active.get_mut(&self.key) {
                *count -= 1;
                if *count == 0 {
                    state.active.remove(&self.key);
                }
            }
            if !state.failed {
                let mut index = state.index.clone();
                if let Ok(used) = index.tick() {
                    if let Some(entry) = index.entries.get_mut(&self.key) {
                        entry.used = used;
                    }
                    // Errors cannot be returned from Drop; commit poisons the
                    // state, and the next explicit operation reports failure.
                    let _ = state.commit(index);
                } else {
                    state.failed = true;
                }
            }
        }
    }
}

impl fmt::Debug for CacheManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CacheManager([redacted])")
    }
}

impl fmt::Debug for CacheLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CacheLease([redacted])")
    }
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;

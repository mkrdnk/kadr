use std::{
    collections::HashSet,
    io::IoSlice,
    path::Path,
    sync::{Arc, LazyLock, Mutex, RwLock, RwLockReadGuard},
};

use anyhow::{Result, anyhow, bail};
use librqbit::{
    ManagedTorrentShared, TorrentMetadata,
    storage::{
        BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage,
        filesystem::FilesystemStorageFactory,
    },
};

#[cfg(unix)]
#[derive(Clone, Hash, PartialEq, Eq)]
struct OutputKey(u64, u64);
#[cfg(not(unix))]
type OutputKey = std::path::PathBuf;

static OPEN_OUTPUTS: LazyLock<Mutex<HashSet<OutputKey>>> = LazyLock::new(Mutex::default);

/// File I/O is synchronous in librqbit. Closing the fence waits for already
/// entered operations and prevents delayed peer or initialization work from
/// touching a released cache tree, even if it still owns an upstream handle.
pub(super) struct OutputLease {
    key: Mutex<Option<OutputKey>>,
    open: Arc<RwLock<bool>>,
}

impl OutputLease {
    pub async fn acquire(path: &Path) -> Result<Self> {
        tokio::fs::create_dir_all(path)
            .await
            .map_err(|_| anyhow!("cannot create torrent output directory"))?;
        #[cfg(unix)]
        let key = {
            use std::os::unix::fs::MetadataExt;
            let metadata = tokio::fs::metadata(path)
                .await
                .map_err(|_| anyhow!("cannot inspect torrent output directory"))?;
            OutputKey(metadata.dev(), metadata.ino())
        };
        #[cfg(not(unix))]
        let key = tokio::fs::canonicalize(path)
            .await
            .map_err(|_| anyhow!("cannot inspect torrent output directory"))?;
        if !OPEN_OUTPUTS.lock().unwrap().insert(key.clone()) {
            bail!("torrent output directory is already in use");
        }
        Ok(Self {
            key: Mutex::new(Some(key)),
            open: Arc::new(RwLock::new(true)),
        })
    }

    pub fn close(&self) {
        *self.open.write().unwrap() = false;
        if let Some(key) = self.key.lock().unwrap().take() {
            OPEN_OUTPUTS.lock().unwrap().remove(&key);
        }
    }

    pub fn factory(&self) -> BoxStorageFactory {
        FencedFactory(self.open.clone()).boxed()
    }
}

impl Drop for OutputLease {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Clone)]
struct FencedFactory(Arc<RwLock<bool>>);

impl StorageFactory for FencedFactory {
    type Storage = FencedStorage;

    fn create(
        &self,
        shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> Result<Self::Storage> {
        Ok(FencedStorage {
            open: self.0.clone(),
            inner: Box::new(FilesystemStorageFactory::default().create(shared, metadata)?),
        })
    }

    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

struct FencedStorage {
    open: Arc<RwLock<bool>>,
    inner: Box<dyn TorrentStorage>,
}

fn enter(open: &RwLock<bool>) -> Result<RwLockReadGuard<'_, bool>> {
    let active = open.read().unwrap();
    if !*active {
        bail!("torrent output is closed");
    }
    Ok(active)
}

impl TorrentStorage for FencedStorage {
    fn init(&mut self, shared: &ManagedTorrentShared, metadata: &TorrentMetadata) -> Result<()> {
        let _active = enter(&self.open)?;
        self.inner.init(shared, metadata)
    }

    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> Result<()> {
        let _active = enter(&self.open)?;
        self.inner.pread_exact(file_id, offset, buf)
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> Result<()> {
        let _active = enter(&self.open)?;
        self.inner.pwrite_all(file_id, offset, buf)
    }

    fn pwrite_all_vectored(
        &self,
        file_id: usize,
        offset: u64,
        bufs: [IoSlice<'_>; 2],
    ) -> Result<usize> {
        let _active = enter(&self.open)?;
        self.inner.pwrite_all_vectored(file_id, offset, bufs)
    }

    fn ensure_file_length(&self, file_id: usize, length: u64) -> Result<()> {
        let _active = enter(&self.open)?;
        self.inner.ensure_file_length(file_id, length)
    }

    fn remove_file(&self, file_id: usize, filename: &Path) -> Result<()> {
        let _active = enter(&self.open)?;
        self.inner.remove_file(file_id, filename)
    }

    fn remove_directory_if_empty(&self, path: &Path) -> Result<()> {
        let _active = enter(&self.open)?;
        self.inner.remove_directory_if_empty(path)
    }

    fn take(&self) -> Result<Box<dyn TorrentStorage>> {
        // Moving the open descriptors does not access the cache tree. Allow
        // upstream to transition to paused even after the fence is closed.
        Ok(Box::new(Self {
            open: self.open.clone(),
            inner: self.inner.take()?,
        }))
    }
}

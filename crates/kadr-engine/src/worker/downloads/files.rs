use std::{
    collections::hash_map::RandomState,
    ffi::{OsStr, OsString},
    fs::File,
    hash::BuildHasher,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use kadr_storage::{DownloadCleanup, DownloadCleanupKind, DownloadCopy, DownloadLocation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

#[cfg(unix)]
#[path = "files/unix.rs"]
mod platform;

#[cfg(windows)]
#[path = "files/windows.rs"]
mod platform;

use platform::*;

#[derive(Clone, Copy)]
enum FileMode {
    Read,
    Create,
    CreateNew,
}

enum Entry {
    Directory,
    File(u64),
    Other,
}

const NAMESPACE: &str = ".kadr-downloads-v1";
const OWNER: &str = "owner";
const STAGE: &str = "video.part";
const CHECKPOINT: &str = "http.checkpoint";
const READY: &str = "ready.record";
const PAYLOAD: &str = "torrent";

fn unsafe_path() -> io::Error {
    io::Error::other("invalid managed download path")
}

fn read_record(dir: &Folder, name: &str) -> io::Result<Vec<u8>> {
    let mut record = Vec::new();
    regular_at(dir, name, FileMode::Read)?
        .take(1025)
        .read_to_end(&mut record)?;
    if record.len() > 1024 {
        return Err(unsafe_path());
    }
    Ok(record)
}

fn write_record(dir: &Folder, name: &str, contents: &[u8]) -> io::Result<()> {
    let temporary = format!(".{name}.new");
    unlink_file(dir, &temporary)?;
    let mut file = regular_at(dir, &temporary, FileMode::CreateNew)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    rename(dir, &temporary, dir, name, true)?;
    sync_dir(dir)
}

fn empty(dir: &Folder, initializing_namespace: bool) -> io::Result<bool> {
    for name in entries(dir)? {
        if name == ".owner.new" || (initializing_namespace && name == "initialize.lock") {
            continue;
        }
        return Ok(false);
    }
    Ok(true)
}

fn nonce() -> String {
    let first = RandomState::new().hash_one("kadr managed download");
    let second = RandomState::new().hash_one("kadr managed download");
    format!("{first:016x}{second:016x}")
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(in crate::worker) fn inside_namespace(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == NAMESPACE)
}

pub(super) fn validate_directory(path: &Path) -> io::Result<()> {
    directory(path).map(|_| ())
}

/// A single running engine owns the durable queue for this database.
pub(super) fn lock(data_directory: &Path) -> io::Result<File> {
    let dir = directory(data_directory)?;
    let file = regular_at(&dir, "downloads.lock", FileMode::Create)?;
    lock_file(&file, false)?;
    Ok(file)
}

pub(super) struct Namespace {
    dir: Folder,
    root: PathBuf,
    owner: String,
}

impl Namespace {
    pub(super) fn owns_path(&self, path: &Path) -> bool {
        self.name(path).is_ok()
    }

    pub(super) fn open(root: &Path, initialize: bool, create_root: bool) -> io::Result<Self> {
        if create_root {
            let parent = directory(root.parent().ok_or_else(unsafe_path)?)?;
            let name = root
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(unsafe_path)?;
            create_dir(&parent, name)?;
        }
        let parent = directory(root)?;
        if initialize {
            create_dir(&parent, NAMESPACE)?;
        }
        let dir = dir_at(&parent, NAMESPACE)?;
        if private_dir(&dir)? != directory_id(&parent)?.0 {
            return Err(unsafe_path());
        }
        if initialize
            && matches!(read_record(&dir, OWNER), Err(error) if error.kind() == io::ErrorKind::NotFound)
        {
            // Distinct Kadr data roots can share a destination. Serialize
            // marker initialization while allowing their job names to coexist.
            let initializer = regular_at(&dir, "initialize.lock", FileMode::Create)?;
            lock_file(&initializer, true)?;
            if matches!(read_record(&dir, OWNER), Err(error) if error.kind() == io::ErrorKind::NotFound)
            {
                if !empty(&dir, true)? {
                    return Err(unsafe_path());
                }
                write_record(&dir, OWNER, nonce().as_bytes())?;
            }
        }
        let owner = String::from_utf8(read_record(&dir, OWNER)?).map_err(|_| unsafe_path())?;
        if !hex(&owner, 32) {
            return Err(unsafe_path());
        }
        Ok(Self {
            dir,
            root: root.to_owned(),
            owner,
        })
    }

    pub(super) fn location(&self, extension: &str, torrent_hash: Option<&str>) -> DownloadLocation {
        let mut stem = format!("{}-{}", self.owner, nonce());
        if let Some(hash) = torrent_hash {
            stem.push('-');
            stem.push_str(&format!("{:x}", Sha256::digest(hash.as_bytes())));
        }
        let base = self.root.join(NAMESPACE);
        DownloadLocation {
            root: self.root.clone(),
            work_dir: base.join(format!("{stem}.work")),
            output_path: base.join(format!("{stem}.{extension}")),
        }
    }

    fn name<'a>(&self, path: &'a Path) -> io::Result<(&'a str, &'a str)> {
        if path.parent() != Some(self.root.join(NAMESPACE).as_path()) {
            return Err(unsafe_path());
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(unsafe_path)?;
        let (stem, extension) = name.split_once('.').ok_or_else(unsafe_path)?;
        let mut parts = stem.split('-');
        if parts.next() != Some(&self.owner)
            || !parts.next().is_some_and(|part| hex(part, 32))
            || parts.next().is_some_and(|part| !hex(part, 64))
            || parts.next().is_some()
            || extension.is_empty()
            || !extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
        {
            return Err(unsafe_path());
        }
        Ok((name, stem))
    }

    fn current(&self) -> io::Result<()> {
        let reopened = Self::open(&self.root, false, false)?;
        if directory_id(&self.dir)? != directory_id(&reopened.dir)? || self.owner != reopened.owner
        {
            return Err(unsafe_path());
        }
        Ok(())
    }

    fn open_output(&self, output: &Path) -> io::Result<(File, u64)> {
        let (name, stem) = self.name(output)?;
        if name.ends_with(".work") {
            return Err(unsafe_path());
        }
        let record = read_record(&self.dir, &format!("{stem}.ready"))?;
        let expected: Identity = serde_json::from_slice(&record).map_err(|_| unsafe_path())?;
        let file = regular_at(&self.dir, name, FileMode::Read)?;
        let actual = Identity::read(&file)?;
        if expected != actual {
            return Err(unsafe_path());
        }
        Ok((file, actual.bytes))
    }
}

pub(super) fn ready_file(copy: &DownloadCopy) -> io::Result<File> {
    let namespace = Namespace::open(&copy.root, false, false)?;
    let (file, bytes) = namespace.open_output(&copy.path)?;
    if bytes != copy.bytes {
        return Err(unsafe_path());
    }
    Ok(file)
}

pub(super) fn available(root: &Path, default: bool) -> Option<u64> {
    let folder = match directory(root) {
        Ok(folder) => folder,
        Err(error) if default && error.kind() == io::ErrorKind::NotFound => {
            directory(root.parent()?).ok()?
        }
        Err(_) => return None,
    };
    space(&folder).ok()
}

#[derive(Serialize, Deserialize, Eq, PartialEq)]
struct Identity {
    inode: u64,
    bytes: u64,
    modified: i64,
    modified_nanos: u32,
}

impl Identity {
    fn read(file: &File) -> io::Result<Self> {
        let (inode, bytes, modified, modified_nanos) = file_identity(file)?;
        Ok(Self {
            inode,
            bytes,
            modified,
            modified_nanos,
        })
    }
}

pub(super) struct JobFiles {
    pub(super) location: DownloadLocation,
    namespace: Namespace,
    work: Folder,
}

impl JobFiles {
    pub(super) fn online(location: &DownloadLocation) -> bool {
        Namespace::open(&location.root, false, false)
            .and_then(|namespace| namespace.name(&location.work_dir).map(|_| ()))
            .is_ok()
    }

    pub(super) fn published(location: &DownloadLocation) -> io::Result<Option<u64>> {
        let namespace = Namespace::open(&location.root, false, false)?;
        match namespace.open_output(&location.output_path) {
            Ok((_, bytes)) => {
                sync_dir(&namespace.dir)?;
                Ok(Some(bytes))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (name, _) = namespace.name(&location.output_path)?;
                match entry_exists(&namespace.dir, name)? {
                    false => Ok(None),
                    true => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
                }
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn open(location: DownloadLocation) -> io::Result<Self> {
        let namespace = Namespace::open(&location.root, false, false)?;
        let (name, work_stem) = namespace.name(&location.work_dir)?;
        let (_, output_stem) = namespace.name(&location.output_path)?;
        if work_stem != output_stem || !name.ends_with(".work") {
            return Err(unsafe_path());
        }
        create_dir(&namespace.dir, name)?;
        let work = dir_at(&namespace.dir, name)?;
        verify_work(&namespace, &work, true, work_stem)?;
        Ok(Self {
            location,
            namespace,
            work,
        })
    }

    pub(super) fn matches_torrent(&self, info_hash: &str) -> bool {
        let pin = self
            .location
            .work_dir
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.split('-').nth(2));
        pin.is_some_and(|pin| pin == format!("{:x}", Sha256::digest(info_hash.as_bytes())))
    }

    pub(super) fn torrent_root(&self) -> io::Result<PathBuf> {
        self.namespace.current()?;
        let (name, _) = self.namespace.name(&self.location.work_dir)?;
        if directory_id(&dir_at(&self.namespace.dir, name)?)? != directory_id(&self.work)? {
            return Err(unsafe_path());
        }
        create_dir(&self.work, PAYLOAD)?;
        let root = dir_at(&self.work, PAYLOAD)?;
        if private_dir(&root)? != directory_id(&self.work)?.0 {
            return Err(unsafe_path());
        }
        platform_path(&self.location.work_dir.join(PAYLOAD))
    }

    pub(super) fn ensure_space(&self, remaining: u64) -> io::Result<()> {
        if space(&self.work)? < remaining {
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        Ok(())
    }

    pub(super) fn stage(
        &self,
        key: Option<&str>,
        total: u64,
        cancel: &CancellationToken,
    ) -> io::Result<(File, u64, Sha256)> {
        use std::io::{Seek, SeekFrom};

        let mut file = regular_at(&self.work, STAGE, FileMode::Create)?;
        let length = file.metadata()?.len();
        let checkpoint = read_record(&self.work, CHECKPOINT)
            .ok()
            .and_then(|record| serde_json::from_slice::<Checkpoint>(&record).ok());
        let mut digest = Sha256::new();
        let mut offset = 0;
        if let (Some(key), Some(record)) = (key, checkpoint)
            && record.key == key
            && record.offset <= length
            && record.offset <= total
        {
            let mut prefix = (&mut file).take(record.offset);
            let mut chunk = vec![0; 1024 * 1024];
            while prefix.limit() != 0 {
                if cancel.is_cancelled() {
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                let count = prefix.read(&mut chunk)?;
                if count == 0 {
                    break;
                }
                digest.update(&chunk[..count]);
            }
            if prefix.limit() == 0 && format!("{:x}", digest.clone().finalize()) == record.digest {
                offset = record.offset;
            }
        }
        if offset == 0 {
            digest = Sha256::new();
            unlink_file(&self.work, CHECKPOINT)?;
            sync_dir(&self.work)?;
        }
        file.set_len(offset)?;
        file.seek(SeekFrom::Start(offset))?;
        Ok((file, offset, digest))
    }

    pub(super) fn checkpoint(
        &self,
        file: &File,
        key: &str,
        offset: u64,
        digest: &Sha256,
    ) -> io::Result<()> {
        file.sync_data()?;
        let record = serde_json::to_vec(&Checkpoint {
            key: key.to_owned(),
            offset,
            digest: format!("{:x}", digest.clone().finalize()),
        })?;
        write_record(&self.work, CHECKPOINT, &record)
    }

    pub(super) fn payload_allocated(&self) -> io::Result<u64> {
        let payload = dir_at(&self.work, PAYLOAD)?;
        allocated(&payload, directory_id(&self.work)?.0)
    }

    pub(super) fn publish(&self, file: File, bytes: u64) -> io::Result<()> {
        file.sync_all()?;
        self.namespace.current()?;
        let (name, stem) = self.namespace.name(&self.location.output_path)?;
        let written = Identity::read(&file)?;
        drop(file);
        // NTFS can update the last-write timestamp when the writer closes.
        let identity = Identity::read(&regular_at(&self.work, STAGE, FileMode::Read)?)?;
        if identity.bytes != bytes
            || identity.inode != written.inode
            || (cfg!(unix) && identity != written)
        {
            return Err(unsafe_path());
        }
        let record = serde_json::to_vec(&identity)?;
        write_record(&self.work, READY, &record)?;
        let record_name = format!("{stem}.ready");
        // Publish the identity first. Recovery only trusts it together with its exact video.
        rename(&self.work, READY, &self.namespace.dir, &record_name, true)?;
        sync_dir(&self.namespace.dir)?;
        rename(&self.work, STAGE, &self.namespace.dir, name, false)?;
        sync_dir(&self.namespace.dir)?;
        sync_dir(&self.work)
    }
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    key: String,
    offset: u64,
    digest: String,
}

fn allocated(dir: &Folder, device: Device) -> io::Result<u64> {
    let mut bytes = 0u64;
    for name in entries(dir)? {
        let stat = stat_entry(dir, &name, device)?;
        let count = match stat {
            Entry::Directory => {
                let child = dir_at(dir, &name)?;
                if directory_id(&child)?.0 != device {
                    return Err(unsafe_path());
                }
                allocated(&child, device)?
            }
            Entry::File(bytes) => bytes,
            Entry::Other => return Err(unsafe_path()),
        };
        bytes = bytes.saturating_add(count);
    }
    Ok(bytes)
}

fn verify_work(
    namespace: &Namespace,
    work: &Folder,
    initialize: bool,
    stem: &str,
) -> io::Result<()> {
    if private_dir(work)? != directory_id(&namespace.dir)?.0 {
        return Err(unsafe_path());
    }
    if initialize
        && matches!(read_record(work, OWNER), Err(error) if error.kind() == io::ErrorKind::NotFound)
    {
        if !empty(work, false)? {
            return Err(unsafe_path());
        }
        write_record(work, OWNER, stem.as_bytes())?;
    }
    if read_record(work, OWNER)? != stem.as_bytes() {
        return Err(unsafe_path());
    }
    Ok(())
}

pub(super) fn cleanup(cleanup: &DownloadCleanup) -> io::Result<()> {
    let namespace = Namespace::open(&cleanup.root, false, false)?;
    let (name, stem) = namespace.name(&cleanup.path)?;
    match cleanup.kind {
        DownloadCleanupKind::WorkDirectory if name.ends_with(".work") => {
            match dir_at(&namespace.dir, name) {
                Ok(work) => {
                    // A missing marker is legitimate only for interrupted initialization or cleanup.
                    if let Err(error) = verify_work(&namespace, &work, false, stem)
                        && (error.kind() != io::ErrorKind::NotFound || !empty(&work, false)?)
                    {
                        return Err(error);
                    }
                    remove_contents(&work, directory_id(&namespace.dir)?.0, true)?;
                    drop(work);
                    remove_directory(&namespace.dir, OsStr::new(name))?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        DownloadCleanupKind::OutputFile if !name.ends_with(".work") => {
            match namespace.open_output(&cleanup.path) {
                Ok(_) => unlink_file(&namespace.dir, name)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    // The marker is written before the video. A file without it
                    // can only be foreign. Never unlink that file.
                    if entry_exists(&namespace.dir, name)? {
                        return Err(unsafe_path());
                    }
                }
                Err(error) => return Err(error),
            }
            unlink_file(&namespace.dir, &format!("{stem}.ready"))?;
        }
        _ => return Err(unsafe_path()),
    }
    sync_dir(&namespace.dir)
}

fn remove_contents(dir: &Folder, device: Device, keep_owner_last: bool) -> io::Result<()> {
    for name in entries(dir)? {
        if keep_owner_last && name == OWNER {
            continue;
        }
        if matches!(stat_entry(dir, &name, device)?, Entry::Directory) {
            {
                let child = dir_at(dir, &name)?;
                if directory_id(&child)?.0 != device {
                    return Err(unsafe_path());
                }
                remove_contents(&child, device, false)?;
            }
            remove_directory(dir, &name)?;
        } else {
            remove_leaf(dir, &name)?;
        }
    }
    if keep_owner_last {
        unlink_file(dir, OWNER)?;
    }
    sync_dir(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use kadr_storage::DownloadId;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    #[cfg(unix)]
    #[test]
    fn refuses_foreign_output_and_work_symlink_without_modifying_them() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let namespace = Namespace::open(root, true, false).unwrap();
        let location = namespace.location("mp4", None);
        let foreign = root.join("foreign");
        std::fs::create_dir(&foreign).unwrap();
        std::fs::write(foreign.join("leave-alone"), b"foreign").unwrap();
        std::fs::write(&location.output_path, b"collision").unwrap();
        assert_eq!(
            JobFiles::published(&location).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        symlink(&foreign, &location.work_dir).unwrap();
        assert!(JobFiles::open(location.clone()).is_err());
        for (kind, path) in [
            (DownloadCleanupKind::WorkDirectory, &location.work_dir),
            (DownloadCleanupKind::OutputFile, &location.output_path),
        ] {
            assert!(
                cleanup(&DownloadCleanup {
                    id: DownloadId::new(1).unwrap(),
                    kind,
                    root: root.to_owned(),
                    path: path.clone(),
                })
                .is_err()
            );
        }
        assert_eq!(std::fs::read(&location.output_path).unwrap(), b"collision");
        assert_eq!(
            std::fs::read(foreign.join("leave-alone")).unwrap(),
            b"foreign"
        );
    }

    #[test]
    fn checks_interrupted_publication_and_revalidates_saved_http_prefix() {
        let temp = tempfile::tempdir().unwrap();
        let namespace = Namespace::open(temp.path(), true, false).unwrap();
        let location = namespace.location("mp4", None);
        let files = JobFiles::open(location.clone()).unwrap();
        let cancel = CancellationToken::new();
        let (mut file, offset, mut digest) = files.stage(Some("key"), 8, &cancel).unwrap();
        assert_eq!(offset, 0);
        file.write_all(b"abcd").unwrap();
        digest.update(b"abcd");
        files.checkpoint(&file, "key", 4, &digest).unwrap();
        file.write_all(b"uncommitted").unwrap();
        drop(file);
        let (mut file, offset, _) = files.stage(Some("key"), 8, &cancel).unwrap();
        assert_eq!(offset, 4);
        assert_eq!(file.metadata().unwrap().len(), 4);
        file.write_all(b"efgh").unwrap();
        files.publish(file, 8).unwrap();
        // This is the filesystem state if SQLite has not yet committed the ready row.
        assert_eq!(JobFiles::published(&location).unwrap(), Some(8));
        assert_eq!(std::fs::read(&location.output_path).unwrap(), b"abcdefgh");
    }
}

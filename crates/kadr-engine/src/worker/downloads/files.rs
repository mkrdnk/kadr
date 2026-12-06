use std::{
    collections::hash_map::RandomState,
    fs::File,
    hash::BuildHasher,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

use kadr_storage::{DownloadCleanup, DownloadCleanupKind, DownloadCopy, DownloadLocation};
use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags, RenameFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

const NAMESPACE: &str = ".kadr-downloads-v1";
const OWNER: &str = "owner";
const STAGE: &str = "video.part";
const CHECKPOINT: &str = "http.checkpoint";
const READY: &str = "ready.record";
const PAYLOAD: &str = "torrent";

fn unsafe_path() -> io::Error {
    io::Error::other("invalid managed download path")
}

fn flags() -> OFlags {
    OFlags::NOFOLLOW | OFlags::CLOEXEC
}

fn dir_at(parent: &File, name: impl AsRef<Path>) -> io::Result<File> {
    Ok(fs::openat(
        parent,
        name.as_ref(),
        flags() | OFlags::RDONLY | OFlags::DIRECTORY,
        Mode::empty(),
    )?
    .into())
}

fn directory(path: &Path) -> io::Result<File> {
    let path = platform_path(path)?;
    if !path.is_absolute() {
        return Err(unsafe_path());
    }
    let mut dir = File::open("/")?;
    for component in path.components().skip(1) {
        let Component::Normal(name) = component else {
            return Err(unsafe_path());
        };
        dir = dir_at(&dir, name)?;
    }
    Ok(dir)
}

fn platform_path(path: &Path) -> io::Result<PathBuf> {
    // Match the fixed, system-owned Darwin aliases accepted by the cache.
    #[cfg(target_os = "macos")]
    for (alias, physical) in [("/tmp", "/private/tmp"), ("/var", "/private/var")] {
        use std::os::unix::fs::MetadataExt;
        if let Ok(suffix) = path.strip_prefix(alias) {
            let metadata = std::fs::symlink_metadata(alias)?;
            if metadata.is_symlink() {
                let target = std::fs::read_link(alias)?;
                if metadata.uid() != 0
                    || (target != Path::new(physical) && target != Path::new(&physical[1..]))
                {
                    return Err(unsafe_path());
                }
                return Ok(Path::new(physical).join(suffix));
            }
        }
    }
    Ok(path.to_owned())
}

fn private_dir(dir: &File) -> io::Result<fs::Stat> {
    let stat = fs::fstat(dir)?;
    if stat.st_uid != rustix::process::geteuid().as_raw() || stat.st_mode & 0o022 != 0 {
        return Err(unsafe_path());
    }
    Ok(stat)
}

fn regular_at(dir: &File, name: &str, mode: OFlags) -> io::Result<File> {
    let fd = fs::openat(
        dir,
        name,
        flags() | OFlags::NONBLOCK | mode,
        Mode::RUSR | Mode::WUSR,
    )?;
    let stat = fs::fstat(&fd)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || stat.st_nlink != 1
        || stat.st_uid != rustix::process::geteuid().as_raw()
    {
        return Err(unsafe_path());
    }
    Ok(fd.into())
}

fn create_dir(parent: &File, name: &str) -> io::Result<()> {
    match fs::mkdirat(parent, name, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
        Ok(()) => parent.sync_all(),
        Err(rustix::io::Errno::EXIST) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn read_record(dir: &File, name: &str) -> io::Result<Vec<u8>> {
    let mut record = Vec::new();
    regular_at(dir, name, OFlags::RDONLY)?
        .take(1025)
        .read_to_end(&mut record)?;
    if record.len() > 1024 {
        return Err(unsafe_path());
    }
    Ok(record)
}

fn write_record(dir: &File, name: &str, contents: &[u8]) -> io::Result<()> {
    let temporary = format!(".{name}.new");
    unlink_file(dir, &temporary)?;
    let mut file = regular_at(
        dir,
        &temporary,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
    )?;
    file.write_all(contents)?;
    file.sync_all()?;
    fs::renameat(dir, &temporary, dir, name)?;
    dir.sync_all()
}

fn unlink_file(dir: &File, name: &str) -> io::Result<()> {
    match fs::unlinkat(dir, name, AtFlags::empty()) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn empty(dir: &File, initializing_namespace: bool) -> io::Result<bool> {
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if matches!(name, b"." | b".." | b".owner.new")
            || (initializing_namespace && name == b"initialize.lock")
        {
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
    let file = regular_at(&dir, "downloads.lock", OFlags::RDWR | OFlags::CREATE)?;
    fs::flock(&file, fs::FlockOperation::NonBlockingLockExclusive)?;
    Ok(file)
}

pub(super) struct Namespace {
    dir: File,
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
        if private_dir(&dir)?.st_dev != fs::fstat(&parent)?.st_dev {
            return Err(unsafe_path());
        }
        if initialize
            && matches!(read_record(&dir, OWNER), Err(error) if error.kind() == io::ErrorKind::NotFound)
        {
            // Distinct Kadr data roots can share a destination. Serialize
            // marker initialization while allowing their job names to coexist.
            let initializer = regular_at(&dir, "initialize.lock", OFlags::RDWR | OFlags::CREATE)?;
            fs::flock(&initializer, fs::FlockOperation::LockExclusive)?;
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
        let old = fs::fstat(&self.dir)?;
        let current = fs::fstat(&reopened.dir)?;
        if old.st_dev != current.st_dev
            || old.st_ino != current.st_ino
            || self.owner != reopened.owner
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
        let file = regular_at(&self.dir, name, OFlags::RDONLY)?;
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

fn space(dir: &File) -> io::Result<u64> {
    let stat = fs::fstatvfs(dir)?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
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
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok(Self {
            inode: metadata.ino(),
            bytes: metadata.len(),
            modified: metadata.mtime(),
            modified_nanos: metadata
                .mtime_nsec()
                .try_into()
                .map_err(|_| unsafe_path())?,
        })
    }
}

pub(super) struct JobFiles {
    pub(super) location: DownloadLocation,
    namespace: Namespace,
    work: File,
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
                namespace.dir.sync_all()?;
                Ok(Some(bytes))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (name, _) = namespace.name(&location.output_path)?;
                match fs::statat(&namespace.dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                    Err(rustix::io::Errno::NOENT) => Ok(None),
                    Err(error) => Err(error.into()),
                    Ok(_) => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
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
        let current = fs::fstat(dir_at(&self.namespace.dir, name)?)?;
        let expected = fs::fstat(&self.work)?;
        if current.st_dev != expected.st_dev || current.st_ino != expected.st_ino {
            return Err(unsafe_path());
        }
        create_dir(&self.work, PAYLOAD)?;
        let root = dir_at(&self.work, PAYLOAD)?;
        if private_dir(&root)?.st_dev != fs::fstat(&self.work)?.st_dev {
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

        let mut file = regular_at(&self.work, STAGE, OFlags::RDWR | OFlags::CREATE)?;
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
            self.work.sync_all()?;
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
        allocated(&payload, fs::fstat(&self.work)?.st_dev)
    }

    pub(super) fn publish(&self, file: &File, bytes: u64) -> io::Result<()> {
        file.sync_all()?;
        self.namespace.current()?;
        let (name, stem) = self.namespace.name(&self.location.output_path)?;
        let identity = Identity::read(file)?;
        if identity.bytes != bytes
            || Identity::read(&regular_at(&self.work, STAGE, OFlags::RDONLY)?)? != identity
        {
            return Err(unsafe_path());
        }
        let record = serde_json::to_vec(&identity)?;
        write_record(&self.work, READY, &record)?;
        let record_name = format!("{stem}.ready");
        // Publish the identity first. Recovery only trusts it together with its exact video.
        fs::renameat(&self.work, READY, &self.namespace.dir, &record_name)?;
        self.namespace.dir.sync_all()?;
        fs::renameat_with(
            &self.work,
            STAGE,
            &self.namespace.dir,
            name,
            RenameFlags::NOREPLACE,
        )?;
        self.namespace.dir.sync_all()?;
        self.work.sync_all()
    }
}

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    key: String,
    offset: u64,
    digest: String,
}

fn allocated(dir: &File, device: fs::Dev) -> io::Result<u64> {
    let mut bytes = 0u64;
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let stat = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if stat.st_dev != device {
            return Err(unsafe_path());
        }
        let count = match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => {
                let child = dir_at(dir, Path::new(std::ffi::OsStr::from_bytes(name.to_bytes())))?;
                if fs::fstat(&child)?.st_dev != device {
                    return Err(unsafe_path());
                }
                allocated(&child, device)?
            }
            FileType::RegularFile if stat.st_nlink == 1 => u64::try_from(stat.st_blocks)
                .map_err(|_| unsafe_path())?
                .saturating_mul(512),
            _ => return Err(unsafe_path()),
        };
        bytes = bytes.saturating_add(count);
    }
    Ok(bytes)
}

fn verify_work(namespace: &Namespace, work: &File, initialize: bool, stem: &str) -> io::Result<()> {
    if private_dir(work)?.st_dev != fs::fstat(&namespace.dir)?.st_dev {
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
                    if let Err(error) = verify_work(&namespace, &work, false, stem) {
                        if error.kind() != io::ErrorKind::NotFound || !empty(&work, false)? {
                            return Err(error);
                        }
                    }
                    remove_contents(&work, fs::fstat(&namespace.dir)?.st_dev, true)?;
                    fs::unlinkat(&namespace.dir, name, AtFlags::REMOVEDIR)?;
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
                    match fs::statat(&namespace.dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                        Err(rustix::io::Errno::NOENT) => {}
                        Err(error) => return Err(error.into()),
                        Ok(_) => return Err(unsafe_path()),
                    }
                }
                Err(error) => return Err(error),
            }
            unlink_file(&namespace.dir, &format!("{stem}.ready"))?;
        }
        _ => return Err(unsafe_path()),
    }
    namespace.dir.sync_all()
}

fn remove_contents(dir: &File, device: fs::Dev, keep_owner_last: bool) -> io::Result<()> {
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..")
            || (keep_owner_last && name.to_bytes() == OWNER.as_bytes())
        {
            continue;
        }
        let stat = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if stat.st_dev != device {
            return Err(unsafe_path());
        }
        if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
            let child = dir_at(dir, Path::new(std::ffi::OsStr::from_bytes(name.to_bytes())))?;
            if fs::fstat(&child)?.st_dev != device {
                return Err(unsafe_path());
            }
            remove_contents(&child, device, false)?;
            fs::unlinkat(dir, name, AtFlags::REMOVEDIR)?;
        } else {
            fs::unlinkat(dir, name, AtFlags::empty())?;
        }
    }
    if keep_owner_last {
        unlink_file(dir, OWNER)?;
    }
    dir.sync_all()
}

use std::os::unix::ffi::OsStrExt;

#[cfg(test)]
mod tests {
    use super::*;
    use kadr_storage::DownloadId;
    use std::os::unix::fs::symlink;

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
        files.publish(&file, 8).unwrap();
        // This is the filesystem state if SQLite has not yet committed the ready row.
        assert_eq!(JobFiles::published(&location).unwrap(), Some(8));
        assert_eq!(std::fs::read(&location.output_path).unwrap(), b"abcdefgh");
    }
}

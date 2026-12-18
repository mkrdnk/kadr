use super::{Entry, FileMode, OsStr, OsString, unsafe_path};
use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags, RenameFlags};
use std::os::unix::ffi::OsStrExt;
use std::{
    fs::File,
    io,
    path::{Component, Path, PathBuf},
};

pub(super) type Folder = File;
pub(super) type Device = fs::Dev;

fn flags() -> OFlags {
    OFlags::NOFOLLOW | OFlags::CLOEXEC
}

pub(super) fn dir_at(parent: &File, name: impl AsRef<Path>) -> io::Result<File> {
    Ok(fs::openat(
        parent,
        name.as_ref(),
        flags() | OFlags::RDONLY | OFlags::DIRECTORY,
        Mode::empty(),
    )?
    .into())
}

pub(super) fn directory(path: &Path) -> io::Result<File> {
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

pub(super) fn platform_path(path: &Path) -> io::Result<PathBuf> {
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

pub(super) fn private_dir(dir: &File) -> io::Result<Device> {
    let stat = fs::fstat(dir)?;
    if stat.st_uid != rustix::process::geteuid().as_raw() || stat.st_mode & 0o022 != 0 {
        return Err(unsafe_path());
    }
    Ok(stat.st_dev)
}

pub(super) fn regular_at(dir: &File, name: &str, mode: FileMode) -> io::Result<File> {
    let mode = match mode {
        FileMode::Read => OFlags::RDONLY,
        FileMode::Create => OFlags::RDWR | OFlags::CREATE,
        FileMode::CreateNew => OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
    };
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

pub(super) fn create_dir(parent: &File, name: &str) -> io::Result<()> {
    match fs::mkdirat(parent, name, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
        Ok(()) => parent.sync_all(),
        Err(rustix::io::Errno::EXIST) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn unlink_file(dir: &File, name: &str) -> io::Result<()> {
    match fs::unlinkat(dir, name, AtFlags::empty()) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn space(dir: &File) -> io::Result<u64> {
    let stat = fs::fstatvfs(dir)?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

pub(super) fn sync_dir(dir: &Folder) -> io::Result<()> {
    dir.sync_all()
}

pub(super) fn directory_id(dir: &Folder) -> io::Result<(Device, u64)> {
    let stat = fs::fstat(dir)?;
    Ok((stat.st_dev, stat.st_ino))
}

pub(super) fn file_identity(file: &File) -> io::Result<(u64, u64, i64, u32)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    Ok((
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata
            .mtime_nsec()
            .try_into()
            .map_err(|_| unsafe_path())?,
    ))
}

pub(super) fn lock_file(file: &File, wait: bool) -> io::Result<()> {
    let operation = if wait {
        fs::FlockOperation::LockExclusive
    } else {
        fs::FlockOperation::NonBlockingLockExclusive
    };
    Ok(fs::flock(file, operation)?)
}

pub(super) fn rename(
    from: &Folder,
    old: &str,
    to: &Folder,
    new: &str,
    replace: bool,
) -> io::Result<()> {
    if replace {
        fs::renameat(from, old, to, new)?;
    } else {
        fs::renameat_with(from, old, to, new, RenameFlags::NOREPLACE)?;
    }
    Ok(())
}

pub(super) fn entry_exists(dir: &Folder, name: &str) -> io::Result<bool> {
    match fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(rustix::io::Errno::NOENT) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn entries(dir: &Folder) -> io::Result<Vec<OsString>> {
    Dir::read_from(dir)?
        .filter_map(|entry| match entry {
            Ok(entry) if matches!(entry.file_name().to_bytes(), b"." | b"..") => None,
            Ok(entry) => Some(Ok(
                OsStr::from_bytes(entry.file_name().to_bytes()).to_owned()
            )),
            Err(error) => Some(Err(error.into())),
        })
        .collect()
}

pub(super) fn stat_entry(dir: &Folder, name: &OsStr, device: Device) -> io::Result<Entry> {
    let stat = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if stat.st_dev != device {
        return Err(unsafe_path());
    }
    Ok(match FileType::from_raw_mode(stat.st_mode) {
        FileType::Directory => Entry::Directory,
        FileType::RegularFile if stat.st_nlink == 1 => Entry::File(
            u64::try_from(stat.st_blocks)
                .map_err(|_| unsafe_path())?
                .saturating_mul(512),
        ),
        _ => Entry::Other,
    })
}

pub(super) fn remove_directory(dir: &Folder, name: &OsStr) -> io::Result<()> {
    Ok(fs::unlinkat(dir, name, AtFlags::REMOVEDIR)?)
}

pub(super) fn remove_leaf(dir: &Folder, name: &OsStr) -> io::Result<()> {
    Ok(fs::unlinkat(dir, name, AtFlags::empty())?)
}

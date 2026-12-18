use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    path::{Path, PathBuf},
};

use fs2::FileExt;
use kadr_cache::windows_fs::{self as fs, FileMode as WindowsMode};

use super::{Entry, FileMode, unsafe_path};

pub(super) type Folder = cap_std::fs::Dir;
pub(super) type Device = u32;

pub(super) fn directory(path: &Path) -> io::Result<Folder> {
    fs::absolute_dir(path, false)
}

pub(super) fn platform_path(path: &Path) -> io::Result<PathBuf> {
    fs::validate(path)?;
    Ok(path.to_owned())
}

pub(super) fn dir_at(dir: &Folder, name: impl AsRef<Path>) -> io::Result<Folder> {
    fs::open_dir(dir, name.as_ref())
}

pub(super) fn create_dir(dir: &Folder, name: &str) -> io::Result<()> {
    fs::create_dir(dir, Path::new(name))
}

pub(super) use fs::{directory_id, free_space as space};

pub(super) fn private_dir(dir: &Folder) -> io::Result<Device> {
    Ok(directory_id(dir)?.0)
}

pub(super) fn regular_at(dir: &Folder, name: &str, mode: FileMode) -> io::Result<File> {
    let mode = match mode {
        FileMode::Read => WindowsMode::Read,
        FileMode::Create => WindowsMode::Create,
        FileMode::CreateNew => WindowsMode::CreateNew,
    };
    fs::open_file(dir, Path::new(name), mode)
}

pub(super) fn file_identity(file: &File) -> io::Result<(u64, u64, i64, u32)> {
    let (inode, bytes, ticks) = fs::file_id_and_times(file)?;
    // FILETIME counts 100 ns ticks. Use both halves of the timestamp.
    Ok((
        inode,
        bytes,
        (ticks / 10_000_000) as i64,
        ((ticks % 10_000_000) * 100) as u32,
    ))
}

pub(super) fn lock_file(file: &File, wait: bool) -> io::Result<()> {
    if wait {
        FileExt::lock_exclusive(file)
    } else {
        FileExt::try_lock_exclusive(file)
    }
}

pub(super) fn rename(
    from: &Folder,
    old: &str,
    to: &Folder,
    new: &str,
    replace: bool,
) -> io::Result<()> {
    fs::rename(from, Path::new(old), to, Path::new(new), replace)
}

pub(super) fn sync_dir(_: &Folder) -> io::Result<()> {
    // Record and video data are flushed before their write-through renames.
    Ok(())
}

pub(super) fn entry_exists(dir: &Folder, name: &str) -> io::Result<bool> {
    match fs::stat(dir, Path::new(name)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn entries(dir: &Folder) -> io::Result<Vec<OsString>> {
    dir.entries()?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect()
}

pub(super) fn stat_entry(dir: &Folder, name: &OsStr, _: Device) -> io::Result<Entry> {
    let name = Path::new(name);
    let (directory, reparse) = fs::stat(dir, name)?;
    if reparse {
        Ok(Entry::Other)
    } else if directory {
        Ok(Entry::Directory)
    } else {
        let file = fs::open_file(dir, name, WindowsMode::Read)?;
        Ok(Entry::File(file.allocated_size()?))
    }
}

pub(super) fn unlink_file(dir: &Folder, name: &str) -> io::Result<()> {
    fs::remove_file(dir, Path::new(name))
}

pub(super) fn remove_directory(dir: &Folder, name: &OsStr) -> io::Result<()> {
    dir.remove_dir(name)
}

pub(super) fn remove_leaf(dir: &Folder, name: &OsStr) -> io::Result<()> {
    let name = Path::new(name);
    match fs::stat(dir, name)? {
        (true, true) => dir.remove_dir(name),
        (false, _) => fs::remove_file(dir, name),
        (true, false) => Err(unsafe_path()),
    }
}

use std::{
    fs::File,
    path::{Path, PathBuf},
};

use cap_std::fs::Dir;
use fs2::FileExt;

use crate::{
    Error, Result, io_error,
    windows_fs::{self, FileMode},
};

pub(crate) type Device = u32;

pub(crate) fn normalized_path(path: &Path) -> Result<PathBuf> {
    windows_fs::validate(path).map_err(|_| Error::InvalidInput)?;
    Ok(path.to_owned())
}

pub(crate) fn absolute_dir(path: &Path, create: bool) -> Result<Dir> {
    windows_fs::absolute_dir(path, create).map_err(io_error)
}

pub(crate) fn open_dir(dir: &Dir, name: &Path) -> Result<Dir> {
    windows_fs::open_dir(dir, name).map_err(|_| Error::UnsafePath)
}

pub(crate) fn open_file(dir: &Dir, name: &str, create: bool) -> Result<File> {
    let mode = if create {
        FileMode::Create
    } else {
        FileMode::ReadWrite
    };
    windows_fs::open_file(dir, Path::new(name), mode).map_err(io_error)
}

pub(crate) fn new_file(dir: &Dir, name: &str) -> Result<File> {
    windows_fs::open_file(dir, Path::new(name), FileMode::CreateNew).map_err(io_error)
}

pub(crate) fn check_directory(dir: &Dir, _: bool) -> Result<()> {
    // All components were opened without following reparse points. New
    // directories inherit the ACL of the profile or user-selected destination.
    device_of(dir).map(|_| ())
}

pub(crate) fn free_space(dir: &Dir) -> Result<u64> {
    windows_fs::free_space(dir).map_err(io_error)
}

pub(crate) fn block_size(dir: &Dir) -> Result<u64> {
    windows_fs::block_size(dir)
        .map(|size| size.max(512))
        .map_err(io_error)
}

pub(crate) fn device_of(dir: &Dir) -> Result<Device> {
    windows_fs::directory_id(dir)
        .map(|(volume, _)| volume)
        .map_err(io_error)
}

pub(crate) fn visit_files(
    dir: &Dir,
    device: Device,
    path: &mut PathBuf,
    visit: &mut impl FnMut(&Path, &Dir, &Path, u64, u64) -> Result<()>,
) -> Result<()> {
    if device_of(dir)? != device {
        return Err(Error::UnsafePath);
    }
    for entry in dir.entries().map_err(io_error)? {
        let name = entry.map_err(io_error)?.file_name();
        let name = Path::new(&name);
        let (directory, reparse) = windows_fs::stat(dir, name).map_err(io_error)?;
        if reparse {
            return Err(Error::UnsafePath);
        }
        path.push(name);
        if directory {
            visit_files(&open_dir(dir, name)?, device, path, visit)?;
        } else {
            let file = windows_fs::open_file(dir, name, FileMode::Read).map_err(io_error)?;
            let length = file.metadata().map_err(io_error)?.len();
            visit(
                path,
                dir,
                name,
                length,
                file.allocated_size().map_err(io_error)?,
            )?;
        }
        path.pop();
    }
    Ok(())
}

pub(crate) fn remove_tree(dir: &Dir, name: &Path) -> Result<()> {
    windows_fs::remove_tree(dir, name, device_of(dir)?).map_err(io_error)
}

pub(crate) fn sync_dir(_: &Dir) -> Result<()> {
    // Windows cannot flush a directory handle. File data is flushed before the
    // write-through renames that publish the index and finished saves.
    Ok(())
}

pub(crate) fn publish(parent: &Dir, temporary: &Path, name: &Path, replace: bool) -> Result<()> {
    windows_fs::rename(parent, temporary, parent, name, replace).map_err(io_error)
}

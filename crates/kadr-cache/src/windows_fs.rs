//! Handle-relative filesystem operations shared by the Windows cache and download worker.

use std::{
    ffi::{OsString, c_void},
    fs::File,
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsHandle, AsRawHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
};

use cap_primitives::fs::{FollowSymlinks, open_dir_nofollow};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    GetDiskFreeSpaceExW, GetFileInformationByHandle, GetFinalPathNameByHandleW,
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidInput)
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn directory_path(dir: &Dir) -> io::Result<PathBuf> {
    let mut buffer = vec![0; 512];
    loop {
        // The directory handle remains live and the buffer is writable.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                dir.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                0,
            )
        } as usize;
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len < buffer.len() {
            return Ok(OsString::from_wide(&buffer[..len]).into());
        }
        buffer.resize(len + 1, 0);
    }
}

fn information(handle: *mut c_void) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // Callers hold an open File or Dir for the duration of this call.
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(invalid());
    }
    Ok(info)
}

fn leaf(name: &Path) -> io::Result<()> {
    let mut components = name.components();
    if let (Some(Component::Normal(part)), None) = (components.next(), components.next())
        && part == name.as_os_str()
        && !part
            .as_encoded_bytes()
            .iter()
            .any(|byte| matches!(byte, 0 | b':'))
        && !part.as_encoded_bytes().ends_with(b".")
        && !part.as_encoded_bytes().ends_with(b" ")
    {
        return Ok(());
    }
    Err(invalid())
}

pub fn validate(path: &Path) -> io::Result<()> {
    let mut components = path.components();
    if !matches!(
        components.next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    ) || components.next() != Some(Component::RootDir)
    {
        return Err(invalid());
    }
    for component in components {
        leaf(Path::new(component.as_os_str()))?;
    }
    Ok(())
}

pub fn absolute_dir(path: &Path, create: bool) -> io::Result<Dir> {
    validate(path)?;
    let mut components = path.components();
    let mut root = PathBuf::from(components.next().ok_or_else(invalid)?.as_os_str());
    root.push(components.next().ok_or_else(invalid)?.as_os_str());
    let mut dir = Dir::open_ambient_dir(root, ambient_authority())?;
    for component in components {
        let name = Path::new(component.as_os_str());
        if create {
            create_dir(&dir, name)?;
        }
        dir = open_dir(&dir, name)?;
    }
    Ok(dir)
}

pub fn open_dir(dir: &Dir, name: &Path) -> io::Result<Dir> {
    leaf(name)?;
    let parent = File::from(dir.as_handle().try_clone_to_owned()?);
    let child = open_dir_nofollow(&parent, name)?;
    information(child.as_raw_handle())?;
    Ok(Dir::from_std_file(child))
}

pub fn create_dir(dir: &Dir, name: &Path) -> io::Result<()> {
    leaf(name)?;
    match dir.create_dir(name) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

#[derive(Clone, Copy)]
pub enum FileMode {
    Read,
    ReadWrite,
    Create,
    CreateNew,
}

pub fn open_file(dir: &Dir, name: &Path, mode: FileMode) -> io::Result<File> {
    leaf(name)?;
    let mut options = OpenOptions::new();
    options._cap_fs_ext_follow(FollowSymlinks::No);
    match mode {
        FileMode::Read => options.read(true),
        FileMode::ReadWrite => options.read(true).write(true),
        FileMode::Create => options.read(true).write(true).create(true),
        FileMode::CreateNew => options.write(true).create_new(true),
    };
    let file = dir.open_with(name, &options)?.into_std();
    let info = information(file.as_raw_handle())?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 || info.nNumberOfLinks != 1 {
        return Err(invalid());
    }
    Ok(file)
}

pub fn directory_id(dir: &Dir) -> io::Result<(u32, u64)> {
    let info = information(dir.as_raw_handle())?;
    Ok((info.dwVolumeSerialNumber, file_id(&info)))
}

pub fn file_id_and_times(file: &File) -> io::Result<(u64, u64, u64)> {
    let info = information(file.as_raw_handle())?;
    Ok((
        file_id(&info),
        u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow),
        u64::from(info.ftLastWriteTime.dwHighDateTime) << 32
            | u64::from(info.ftLastWriteTime.dwLowDateTime),
    ))
}

fn file_id(info: &BY_HANDLE_FILE_INFORMATION) -> u64 {
    u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow)
}

pub fn free_space(dir: &Dir) -> io::Result<u64> {
    let path = wide(&directory_path(dir)?);
    let mut available = 0;
    // The absolute path comes from the live directory handle.
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(available)
}

pub fn block_size(dir: &Dir) -> io::Result<u64> {
    fs2::allocation_granularity(directory_path(dir)?)
}

pub fn rename(from: &Dir, old: &Path, to: &Dir, new: &Path, replace: bool) -> io::Result<()> {
    leaf(old)?;
    leaf(new)?;
    if directory_id(from)?.0 != directory_id(to)?.0 {
        return Err(invalid());
    }
    let old = wide(&directory_path(from)?.join(old));
    let new = wide(&directory_path(to)?.join(new));
    // Both directory handles pin their names. Without COPY_ALLOWED the move
    // stays on the same volume. WRITE_THROUGH requests synchronous publication.
    let flags = MOVEFILE_WRITE_THROUGH
        | if replace {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
    if unsafe { MoveFileExW(old.as_ptr(), new.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn stat(dir: &Dir, name: &Path) -> io::Result<(bool, bool)> {
    leaf(name)?;
    use cap_primitives::fs::MetadataExt;
    let attrs = dir.symlink_metadata(name)?.file_attributes();
    Ok((
        attrs & FILE_ATTRIBUTE_DIRECTORY != 0,
        attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0,
    ))
}

pub fn remove_file(dir: &Dir, name: &Path) -> io::Result<()> {
    leaf(name)?;
    match dir.remove_file(name) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn remove_tree(dir: &Dir, name: &Path, device: u32) -> io::Result<()> {
    let (directory, reparse) = match stat(dir, name) {
        Ok(info) => info,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if directory {
        if !reparse {
            let child = open_dir(dir, name)?;
            if directory_id(&child)?.0 != device {
                return Err(invalid());
            }
            for entry in child.entries()? {
                remove_tree(&child, Path::new(&entry?.file_name()), device)?;
            }
        }
        dir.remove_dir(name)
    } else {
        remove_file(dir, name)
    }
}

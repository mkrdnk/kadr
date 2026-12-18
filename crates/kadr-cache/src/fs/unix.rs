use std::{
    fs::File,
    path::{Component, Path, PathBuf},
};

use cap_std::fs::Dir;
use rustix::fs::{AtFlags, Mode, OFlags};

use crate::{Error, Result, io_error};

pub(crate) type Device = rustix::fs::Dev;

pub(crate) fn check_directory(dir: &Dir, cache: bool) -> Result<()> {
    let stat = rustix::fs::fstat(dir).map_err(|error| io_error(error.into()))?;
    let forbidden = if cache { 0o077 } else { 0o022 };
    if stat.st_mode & forbidden != 0 || stat.st_uid != rustix::process::geteuid().as_raw() {
        return Err(Error::UnsafePath);
    }
    Ok(())
}

pub(crate) fn block_size(dir: &Dir) -> Result<u64> {
    let stats = rustix::fs::fstatvfs(dir).map_err(|error| io_error(error.into()))?;
    let size = stats.f_frsize.max(512);
    // APFS can back a sparse write with a whole VM page.
    #[cfg(target_os = "macos")]
    let size = size.max(rustix::param::page_size() as u64);
    Ok(size)
}

pub(crate) fn publish(dir: &Dir, temporary: &Path, name: &Path, replace: bool) -> Result<()> {
    if replace {
        dir.rename(temporary, dir, name).map_err(io_error)?;
    } else {
        // An atomic no-clobber publication in the destination directory.
        dir.hard_link(temporary, dir, name).map_err(io_error)?;
        sync_dir(dir)?;
        dir.remove_file(temporary).map_err(io_error)?;
    }
    sync_dir(dir)
}

pub(crate) fn open_dir(parent: &Dir, name: &Path) -> Result<Dir> {
    let fd = rustix::fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| Error::UnsafePath)?;
    Ok(Dir::from_std_file(File::from(fd)))
}

fn validate_absolute(path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::RootDir | Component::Normal(_)))
        || path.as_os_str().as_encoded_bytes().contains(&0)
    {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

/// Normalize only Darwin's fixed, root-owned system aliases. Never
/// canonicalize user-controlled descendants or change other platforms' paths.
pub(crate) fn normalized_path(path: &Path) -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;

        darwin_alias_path(path, |alias| {
            let metadata = std::fs::symlink_metadata(alias).map_err(io_error)?;
            if metadata.file_type().is_symlink() {
                let target = std::fs::read_link(alias).map_err(io_error)?;
                Ok(Some((metadata.uid(), target)))
            } else {
                Ok(None)
            }
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        validate_absolute(path)?;
        Ok(path.to_owned())
    }
}

/// The inspection callback receives only a fixed root entry, never a suffix.
/// Keeping this decision pure lets Linux tests exercise the Darwin allowlist.
#[cfg(any(target_os = "macos", test))]
fn darwin_alias_path(
    path: &Path,
    inspect: impl FnOnce(&Path) -> Result<Option<(u32, PathBuf)>>,
) -> Result<PathBuf> {
    validate_absolute(path)?;
    for (alias, physical, relative) in [
        ("/tmp", "/private/tmp", "private/tmp"),
        ("/var", "/private/var", "private/var"),
    ] {
        if let Ok(suffix) = path.strip_prefix(alias) {
            if let Some((owner, target)) = inspect(Path::new(alias))? {
                if owner != 0
                    || (target.as_os_str() != Path::new(physical).as_os_str()
                        && target.as_os_str() != Path::new(relative).as_os_str())
                {
                    return Err(Error::UnsafePath);
                }
                return Ok(Path::new(physical).join(suffix));
            }
            return Ok(path.to_owned());
        }
    }
    Ok(path.to_owned())
}

/// Walk every component with O_NOFOLLOW after the fixed Darwin prefix rule.
pub(crate) fn absolute_dir(path: &Path, create: bool) -> Result<Dir> {
    let path = normalized_path(path)?;
    let mut dir = Dir::open_ambient_dir("/", cap_std::ambient_authority()).map_err(io_error)?;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => {
                if create {
                    match rustix::fs::mkdirat(&dir, name, Mode::from_raw_mode(0o700)) {
                        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                        Err(error) => return Err(io_error(error.into())),
                    }
                }
                dir = open_dir(&dir, Path::new(name))?;
            }
            _ => return Err(Error::InvalidInput),
        }
    }
    Ok(dir)
}

pub(crate) fn open_file(dir: &Dir, name: &str, create: bool) -> Result<File> {
    let mut flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    if create {
        flags |= OFlags::CREATE;
    }
    let fd = rustix::fs::openat(dir, name, flags, Mode::from_raw_mode(0o600))
        .map_err(|error| io_error(error.into()))?;
    let file = File::from(fd);
    let metadata = file.metadata().map_err(io_error)?;
    use std::os::unix::fs::MetadataExt;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(Error::UnsafePath);
    }
    Ok(file)
}

pub(crate) fn new_file(dir: &Dir, name: &str) -> Result<File> {
    let fd = rustix::fs::openat(
        dir,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )
    .map_err(|error| io_error(error.into()))?;
    Ok(File::from(fd))
}

pub(crate) fn sync_dir(dir: &Dir) -> Result<()> {
    rustix::fs::fsync(dir).map_err(|error| io_error(error.into()))
}

pub(crate) fn free_space(dir: &Dir) -> Result<u64> {
    let stats = rustix::fs::fstatvfs(dir).map_err(|error| io_error(error.into()))?;
    Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
}

/// Visit only regular, private-volume payload files, without following links.
pub(crate) fn visit_files(
    dir: &Dir,
    device: rustix::fs::Dev,
    path: &mut PathBuf,
    visit: &mut impl FnMut(&Path, &Dir, &Path, u64, u64) -> Result<()>,
) -> Result<()> {
    if device_of(dir)? != device {
        return Err(Error::UnsafePath);
    }
    for entry in dir.entries().map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let name = entry.file_name();
        let name = Path::new(&name);
        let stat = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|error| io_error(error.into()))?;
        if stat.st_dev != device {
            return Err(Error::UnsafePath);
        }
        path.push(name);
        match rustix::fs::FileType::from_raw_mode(stat.st_mode) {
            rustix::fs::FileType::Directory => {
                visit_files(&open_dir(dir, name)?, device, path, visit)?;
            }
            rustix::fs::FileType::RegularFile if stat.st_nlink == 1 => {
                let length = u64::try_from(stat.st_size).map_err(|_| Error::Io)?;
                let allocated = u64::try_from(stat.st_blocks)
                    .map_err(|_| Error::Io)?
                    .saturating_mul(512);
                visit(path, dir, name, length, allocated)?;
            }
            _ => return Err(Error::UnsafePath),
        }
        path.pop();
    }
    Ok(())
}

pub(crate) fn device_of(dir: &Dir) -> Result<rustix::fs::Dev> {
    let stat = rustix::fs::fstat(dir).map_err(|error| io_error(error.into()))?;
    Ok(stat.st_dev)
}

/// Unlink leaves (including symlinks) without opening their targets. Opening
/// directories is NOFOLLOW, so a replaced directory can only cause an error.
pub(crate) fn remove_tree(parent: &Dir, name: &Path) -> Result<()> {
    remove_tree_on_device(parent, name, device_of(parent)?)
}

fn remove_tree_on_device(parent: &Dir, name: &Path, device: rustix::fs::Dev) -> Result<()> {
    let metadata = match parent.symlink_metadata(name) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_error(error)),
    };
    if metadata.is_dir() {
        let dir = open_dir(parent, name)?;
        if device_of(&dir)? != device {
            return Err(Error::UnsafePath);
        }
        for entry in dir.entries().map_err(io_error)? {
            remove_tree_on_device(
                &dir,
                Path::new(&entry.map_err(io_error)?.file_name()),
                device,
            )?;
        }
        rustix::fs::unlinkat(parent, name, AtFlags::REMOVEDIR)
            .map_err(|error| io_error(error.into()))?;
    } else {
        rustix::fs::unlinkat(parent, name, AtFlags::empty())
            .map_err(|error| io_error(error.into()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn darwin_aliases_accept_only_expected_root_owned_targets() {
        for (alias, physical, relative) in [
            ("/tmp", "/private/tmp", "private/tmp"),
            ("/var", "/private/var", "private/var"),
        ] {
            for target in [physical, relative] {
                for suffix in ["", "user/cache"] {
                    let path = Path::new(alias).join(suffix);
                    let normalized = darwin_alias_path(&path, |inspected| {
                        assert_eq!(inspected, Path::new(alias));
                        Ok(Some((0, PathBuf::from(target))))
                    })
                    .unwrap();
                    assert_eq!(normalized, Path::new(physical).join(suffix));
                }
            }
        }
    }

    #[test]
    fn darwin_aliases_reject_untrusted_owners_and_nonexact_targets() {
        for (owner, target) in [
            (1000, "/private/tmp"),
            (0, "/private/var"),
            (0, "/somewhere/tmp"),
            (0, "private/./tmp"),
            (0, "/private//tmp"),
            (0, "/private/tmp/../escape"),
            (0, "../private/tmp"),
        ] {
            assert_eq!(
                darwin_alias_path(Path::new("/tmp/user"), |_| {
                    Ok(Some((owner, PathBuf::from(target))))
                }),
                Err(Error::UnsafePath)
            );
        }
        assert_eq!(
            darwin_alias_path(Path::new("/var/user"), |_| {
                Ok(Some((0, PathBuf::from("/private/tmp"))))
            }),
            Err(Error::UnsafePath)
        );
    }

    #[test]
    fn darwin_alias_decision_does_not_inspect_or_resolve_other_components() {
        for path in [
            "/tmpfoo/user",
            "/variable/user",
            "/private/tmp/user",
            "/Users/example/tmp",
            "/home/example/var",
            "/",
        ] {
            assert_eq!(
                darwin_alias_path(Path::new(path), |_| panic!("unexpected root inspection")),
                Ok(PathBuf::from(path))
            );
        }
        assert_eq!(
            darwin_alias_path(Path::new("/tmp/link/child"), |_| {
                Ok(Some((0, PathBuf::from("private/tmp"))))
            }),
            Ok(PathBuf::from("/private/tmp/link/child"))
        );
        assert_eq!(
            darwin_alias_path(Path::new("/tmp/user"), |_| Ok(None)),
            Ok(PathBuf::from("/tmp/user"))
        );
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            normalized_path(Path::new("/tmp/user")),
            Ok(PathBuf::from("/tmp/user"))
        );
    }

    #[test]
    fn darwin_alias_decision_rejects_invalid_paths_before_inspection() {
        for path in [
            "tmp/user",
            "/tmp/../elsewhere",
            "/var/user/../cache",
            "/tmp/\0bad",
        ] {
            assert_eq!(
                darwin_alias_path(Path::new(path), |_| panic!("invalid path inspected")),
                Err(Error::InvalidInput)
            );
        }
    }
}

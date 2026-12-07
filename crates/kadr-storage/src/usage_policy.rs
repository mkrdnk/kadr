//! Policy consent belongs to the profile independently of editable settings.

use std::{
    fs::{self, File},
    io::{self, Read},
};

use crate::{AppPaths, Error, Result, private_file};

const FILE: &str = "usage-policy";

pub fn has_accepted(paths: &AppPaths, revision: u32) -> Result<bool> {
    let path = paths.config_dir().join(FILE);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(Error::Io),
    }
    let mut contents = Vec::new();
    File::open(path)
        .and_then(|file| file.take(12).read_to_end(&mut contents))
        .map_err(|_| Error::Io)?;
    Ok(contents == format!("{revision}\n").as_bytes())
}

pub fn accept(paths: &AppPaths, revision: u32) -> Result<()> {
    let directory = paths.config_dir();
    private_file::prepare(directory, format!("{revision}\n").as_bytes())?
        .persist(directory.join(FILE))
        .map_err(|_| Error::Io)?;
    private_file::sync_directory(directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SettingsFile, Storage};

    #[test]
    fn existing_profile_requires_current_revision_and_reset_preserves_consent() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let paths =
            AppPaths::from_roots(root.join("data"), root.join("config"), root.join("cache"))
                .unwrap();
        let mut storage = Storage::open_default(&paths).unwrap();
        let settings = SettingsFile::new(&paths);
        settings.load_or_migrate(&mut storage).unwrap();
        assert!(!has_accepted(&paths, 1).unwrap());
        accept(&paths, 1).unwrap();
        settings.reset(&mut storage).unwrap();
        assert!(has_accepted(&paths, 1).unwrap());
        assert!(!has_accepted(&paths, 2).unwrap());
        accept(&paths, 2).unwrap();
        assert!(has_accepted(&paths, 2).unwrap());
    }
}

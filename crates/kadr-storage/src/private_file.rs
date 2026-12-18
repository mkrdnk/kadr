use std::{fs, io::Write, path::Path};

use tempfile::NamedTempFile;

use crate::{Error, Result};

pub(crate) fn prepare(directory: &Path, contents: &[u8]) -> Result<NamedTempFile> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory).map_err(|_| Error::Io)?;
    let mut temporary = NamedTempFile::new_in(directory).map_err(|_| Error::Io)?;
    temporary
        .write_all(contents)
        .and_then(|_| temporary.as_file().sync_all())
        .map_err(|_| Error::Io)?;
    Ok(temporary)
}

pub(crate) fn sync_directory(_directory: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(_directory)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| Error::Io)?;
    Ok(())
}

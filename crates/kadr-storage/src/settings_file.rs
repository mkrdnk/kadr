use std::{
    fmt,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

use rusqlite::{Connection, TransactionBehavior};
use toml_edit::{DocumentMut, Item};

use crate::{
    AppPaths, Error, Language, Result, SettingsPatch, Storage, UserSettings, private_file,
    settings_toml::{decode, encode},
};

/// The user-editable settings file. All operations are synchronous.
#[derive(Clone, PartialEq, Eq)]
pub struct SettingsFile {
    path: PathBuf,
    initial_language: Language,
}

enum Publish<'a> {
    Create,
    Update(&'a str),
    Reset,
}

impl fmt::Debug for SettingsFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SettingsFile([redacted])")
    }
}

impl SettingsFile {
    pub fn new(paths: &AppPaths) -> Self {
        Self {
            path: paths.config_dir().join("settings.toml"),
            initial_language: Language::default(),
        }
    }

    /// Language to save when initializing a fresh profile.
    pub fn with_initial_language(mut self, language: Language) -> Self {
        self.initial_language = language;
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read settings before the worker starts, without initializing the profile.
    pub fn read_existing(&self) -> Result<Option<UserSettings>> {
        self.read(false)
            .map(|settings| settings.map(|(_, _, values)| values))
    }

    /// Preview the saved or initial language before opening the database.
    pub fn startup_language(&self) -> Language {
        self.read_existing()
            .map(|settings| settings.map_or(self.initial_language, |settings| settings.language))
            .unwrap_or_default()
    }

    /// Validate the current document or initialize a missing one. The SQLite
    /// marker is committed only after a valid document exists. An interrupted
    /// migration can be retried on the next launch.
    pub fn load_or_migrate(&self, storage: &mut Storage) -> Result<UserSettings> {
        self.read_or_update(storage, &[])
    }

    /// Read the current file, apply one field or section, and atomically replace
    /// it. The returned settings represent disk, including other manual edits.
    pub fn patch(&self, storage: &mut Storage, patch: SettingsPatch) -> Result<UserSettings> {
        self.patch_many(storage, std::slice::from_ref(&patch))
    }

    /// Apply a group of ordered edits in one validation and file replacement.
    pub fn patch_many(
        &self,
        storage: &mut Storage,
        patches: &[SettingsPatch],
    ) -> Result<UserSettings> {
        self.read_or_update(storage, patches)
    }

    /// Explicit recovery replaces the document with the usual defaults, including
    /// when the existing contents fail parsing or validation.
    pub fn reset(&self, storage: &mut Storage) -> Result<UserSettings> {
        let transaction = storage
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let settings = UserSettings::default();
        self.write(&encode(&settings), Publish::Reset)?;
        mark_ready(&transaction)?;
        transaction.commit()?;
        Ok(settings)
    }

    fn read_or_update(
        &self,
        storage: &mut Storage,
        patches: &[SettingsPatch],
    ) -> Result<UserSettings> {
        // Serialize read-modify-write operations across app processes sharing
        // this profile. Manual edits are read from the file at each operation.
        let transaction = storage
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for _ in 0..3 {
            let settings = if let Some((original, mut document, current)) = self.read(true)? {
                let mut next = current.clone();
                for patch in patches {
                    patch.apply(&mut next);
                }
                if next != current {
                    next.validate()?;
                    update_document(&mut document, &encode(&current), &encode(&next));
                    if !self.write(&document, Publish::Update(&original))? {
                        continue;
                    }
                }
                next
            } else {
                let mut initial = initial_settings(&transaction, self.initial_language)?;
                for patch in patches {
                    patch.apply(&mut initial);
                }
                initial.validate()?;
                if !self.write(&encode(&initial), Publish::Create)? {
                    continue;
                }
                initial
            };
            mark_ready(&transaction)?;
            transaction.commit()?;
            return Ok(settings);
        }
        Err(Error::Io)
    }

    fn read(
        &self,
        secure_permissions: bool,
    ) -> Result<Option<(String, DocumentMut, UserSettings)>> {
        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Error::Io),
        };
        if !metadata.is_file() {
            return Err(Error::InvalidSettingsFile("file type"));
        }
        let mut file = File::open(&self.path).map_err(|_| Error::Io)?;
        let mut content = String::new();
        file.read_to_string(&mut content).map_err(|error| {
            if error.kind() == io::ErrorKind::InvalidData {
                Error::InvalidSettingsFile("encoding")
            } else {
                Error::Io
            }
        })?;
        let document = content
            .parse()
            .map_err(|_| Error::InvalidSettingsFile("syntax"))?;
        let settings = decode(&document)?;
        #[cfg(unix)]
        if secure_permissions {
            use std::os::unix::fs::PermissionsExt;
            let mode = metadata.permissions().mode();
            if mode & 0o077 != 0 {
                file.set_permissions(fs::Permissions::from_mode(mode & 0o700))
                    .map_err(|_| Error::Io)?;
            }
        }
        Ok(Some((content, document, settings)))
    }

    /// False means another writer changed the file while the update was prepared.
    fn write(&self, document: &DocumentMut, publish: Publish<'_>) -> Result<bool> {
        let directory = self.path.parent().expect("settings path has a parent");
        let temporary = private_file::prepare(directory, document.to_string().as_bytes())?;
        match publish {
            Publish::Create => match temporary.persist_noclobber(&self.path) {
                Ok(_) => {}
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    return Ok(false);
                }
                Err(_) => return Err(Error::Io),
            },
            Publish::Update(original) => {
                // Manual editors do not participate in the SQLite lock. Check
                // again just before rename and reapply the patch if they saved.
                match fs::read(&self.path) {
                    Ok(contents) if contents == original.as_bytes() => {}
                    Ok(_) => return Ok(false),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
                    Err(_) => return Err(Error::Io),
                }
                temporary.persist(&self.path).map_err(|_| Error::Io)?;
            }
            Publish::Reset => {
                temporary.persist(&self.path).map_err(|_| Error::Io)?;
            }
        }
        private_file::sync_directory(directory)?;
        Ok(true)
    }
}

fn initial_settings(connection: &Connection, initial_language: Language) -> Result<UserSettings> {
    let state: String = connection.query_row(
        "SELECT settings_file_state FROM app_state WHERE singleton = 1",
        [],
        |row| row.get(0),
    )?;
    match state.as_str() {
        "fresh" => Ok(UserSettings {
            language: initial_language,
            ..UserSettings::default()
        }),
        "legacy" => {
            let (resolution, language) = connection.query_row(
                "SELECT preferred_resolution, preferred_language FROM source_preferences
                 WHERE singleton = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let settings = UserSettings::from_legacy(
                Storage::read_legacy_settings(connection)?,
                resolution,
                language,
            );
            settings
                .validate()
                .map_err(|_| Error::CorruptData("legacy user settings"))?;
            Ok(settings)
        }
        // Once the file is authoritative, deletion must never restore old
        // preferences (in particular old network or catalog consent).
        "ready" => Ok(UserSettings::recovery_defaults()),
        _ => Err(Error::CorruptData("settings migration state")),
    }
}

fn mark_ready(connection: &Connection) -> Result<()> {
    connection.execute(
        "UPDATE app_state SET settings_file_state = 'ready'
         WHERE singleton = 1 AND settings_file_state <> 'ready'",
        [],
    )?;
    Ok(())
}

fn update_document(document: &mut DocumentMut, current: &DocumentMut, next: &DocumentMut) {
    for (name, section) in next.iter() {
        let next = section.as_table().expect("encoded settings table");
        let current = current[name].as_table().expect("encoded settings table");
        for (key, old_value) in current.iter() {
            match next.get(key) {
                None => {
                    if let Some(table) = document.get_mut(name).and_then(Item::as_table_like_mut) {
                        table.remove(key);
                    }
                }
                Some(new_value) if old_value.to_string() != new_value.to_string() => {
                    update_value(document, name, key, new_value);
                }
                Some(_) => {}
            }
        }
        for (key, new_value) in next.iter() {
            if !current.contains_key(key) {
                update_value(document, name, key, new_value);
            }
        }
    }
}

fn update_value(document: &mut DocumentMut, section: &str, key: &str, item: &Item) {
    let table = document
        .entry(section)
        .or_insert_with(|| Item::Table(toml_edit::Table::new()))
        .as_table_like_mut()
        .expect("validated settings table");
    let mut value = item.as_value().expect("encoded settings value").clone();
    if let Some(existing) = table.get(key).and_then(Item::as_value) {
        *value.decor_mut() = existing.decor().clone();
    }
    table.insert(key, Item::Value(value));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_keeps_an_edit_made_after_the_patch_was_prepared() {
        let directory = tempfile::tempdir().unwrap();
        let file = SettingsFile {
            path: directory.path().join("settings.toml"),
            initial_language: Language::default(),
        };
        let manual_edit = "[playback]\nplayer = 'vlc'\n";
        fs::write(file.path(), manual_edit).unwrap();
        assert!(
            !file
                .write(&encode(&UserSettings::default()), Publish::Update(""))
                .unwrap()
        );
        assert_eq!(fs::read_to_string(file.path()).unwrap(), manual_edit);
    }
}

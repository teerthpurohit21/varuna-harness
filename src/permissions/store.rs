//! One JSON file in the user's own data folder, where a project can neither read nor write.

use std::io::Write as _;
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::workspace::FileLock;
use crate::{Error, Result};

pub(super) struct Store {
    pub file: &'static str,
    pub lock: &'static str,
    /// What the user does about a damaged file, after "Delete it and".
    pub mend: &'static str,
}

impl Store {
    pub fn load<T: DeserializeOwned + Default>(&self, dir: &Path) -> Result<T> {
        let file = dir.join(self.file);
        match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                Error::Config(format!(
                    "{} is corrupt ({e}). Delete it and {}.",
                    file.display(),
                    self.mend
                ))
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Changes what is there now, so two of these at the same time both count. Only the user can read
    /// the file, and a crash leaves the old one.
    pub fn change<T>(&self, dir: &Path, change: impl FnOnce(&mut T)) -> Result<()>
    where
        T: DeserializeOwned + Default + Serialize,
    {
        std::fs::create_dir_all(dir)?;
        let _lock = FileLock::wait(&dir.join(self.lock))?;
        let mut all = self.load(dir)?;
        change(&mut all);
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&serde_json::to_vec_pretty(&all)?)?;
        file.persist(dir.join(self.file))
            .map_err(|e| Error::Io(e.error))?;
        Ok(())
    }
}

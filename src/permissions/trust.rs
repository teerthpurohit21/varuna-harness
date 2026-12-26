//! Project trust gates project-supplied executable config. An input-loading guard, not a sandbox.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::workspace::Workspace;
use crate::{Error, Result};

const FILE: &str = "trusted.json";

/// Saved per canonical directory in the user data dir. Untrusted by default.
pub fn is_trusted(workspace: &Workspace) -> bool {
    trusted_in(&crate::config::user_data_dir(), workspace)
}

pub fn set_trusted(workspace: &Workspace, trusted: bool) -> Result<()> {
    set_in(&crate::config::user_data_dir(), workspace, trusted)
}

fn load(dir: &Path) -> Result<BTreeSet<PathBuf>> {
    match std::fs::read(dir.join(FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
            Error::Config(format!(
                "{} is corrupt ({e}). Delete it and trust again.",
                dir.join(FILE).display()
            ))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(e.into()),
    }
}

fn trusted_in(dir: &Path, workspace: &Workspace) -> bool {
    // An unreadable list means untrusted.
    load(dir).is_ok_and(|set| set.contains(workspace.root()))
}

fn set_in(dir: &Path, workspace: &Workspace, trusted: bool) -> Result<()> {
    let mut set = load(dir)?;
    if trusted {
        set.insert(workspace.root().to_path_buf());
    } else {
        set.remove(workspace.root());
    }
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&serde_json::to_vec_pretty(&set)?)?;
    file.persist(dir.join(FILE))
        .map_err(|e| Error::Io(e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_by_default_saved_per_canonical_dir_and_revocable() {
        let data = tempfile::tempdir().unwrap();
        let data = data.path().join("not/yet");
        let project = tempfile::tempdir().unwrap();
        let links = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(project.path(), links.path().join("p")).unwrap();
        let ws = Workspace::at(project.path()).unwrap();

        assert!(!trusted_in(&data, &ws));
        set_in(&data, &ws, true).unwrap();
        assert!(trusted_in(
            &data,
            &Workspace::at(links.path().join("p")).unwrap()
        ));
        assert!(!trusted_in(&data, &Workspace::at(links.path()).unwrap()));
        set_in(&data, &ws, false).unwrap();
        assert!(!trusted_in(&data, &ws));
        std::fs::write(data.join(FILE), "junk").unwrap();
        assert!(!trusted_in(&data, &ws));
        assert!(set_in(&data, &ws, true).is_err());
    }
}

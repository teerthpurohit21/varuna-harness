//! What was in a project although no snapshot holds it: packages, build results, secrets.

use std::collections::HashMap;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::permissions::{Place, State};
use crate::workspace::{CACHES, Workspace};
use crate::{Error, Result};

/// So that a turn in a very large folder does not begin with a long wait.
const MAX_ENTRIES: usize = 300_000;

/// How it was at one moment. The paths begin at the top of the repository.
#[derive(Debug, Default)]
pub(super) struct Untracked {
    found: HashMap<PathBuf, Stamp>,
    /// There was more than is looked at.
    pub is_cut: bool,
}

#[derive(Debug, PartialEq)]
enum Stamp {
    Folder,
    File {
        size: u64,
        modified: Option<SystemTime>,
        /// A package manager gives a new file the time that its maker gave it, so on unix also when
        /// anything about it was changed.
        changed: (i64, i64),
    },
}

impl Stamp {
    fn of(found: &Metadata) -> Self {
        #[cfg(unix)]
        let changed = {
            use std::os::unix::fs::MetadataExt;
            (found.ctime(), found.ctime_nsec())
        };
        #[cfg(not(unix))]
        let changed = (0, 0);
        match found.is_dir() {
            true => Self::Folder,
            false => Self::File {
                size: found.len(),
                modified: found.modified().ok(),
                changed,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Since {
    Same,
    New,
    Changed,
}

impl Untracked {
    pub async fn note(workspace: &Workspace, state: &State) -> Result<Self> {
        let place = Place::of(workspace).await;
        let left_out = state.left_out(workspace, &place).await?;
        let noted = tokio::task::spawn_blocking(move || Self::of(&place.top, &left_out));
        noted
            .await
            .map_err(|e| Error::Other(format!("could not look through the project: {e}")))
    }

    fn of(top: &Path, left_out: &[String]) -> Self {
        let mut noted = Self::default();
        for (path, found) in left_out.iter().flat_map(|path| below(&top.join(path))) {
            if noted.found.len() >= MAX_ENTRIES {
                noted.is_cut = true;
                break;
            }
            if let Ok(inside) = path.strip_prefix(top) {
                noted.found.insert(inside.into(), Stamp::of(&found));
            }
        }
        noted
    }

    pub fn compare(&self, inside: &Path, now: &Metadata) -> Since {
        match self.found.get(inside) {
            None => Since::New,
            Some(then) if *then == Stamp::of(now) => Since::Same,
            Some(_) => Since::Changed,
        }
    }

    pub fn had(&self, inside: &Path) -> bool {
        self.found.contains_key(inside)
    }

    /// What is no longer there, without what is in a folder that is gone itself.
    pub fn lost(&self, top: &Path) -> Vec<PathBuf> {
        let is_gone = |path: &Path| top.join(path).symlink_metadata().is_err();
        let mut lost: Vec<PathBuf> = self
            .found
            .keys()
            .filter(|path| is_gone(path))
            .cloned()
            .collect();
        lost.sort();
        lost.dedup_by(|path, above| path.starts_with(above));
        lost
    }

    /// Whether something at this path or below it is not as it was.
    pub fn is_changed_in(&self, top: &Path, inside: &Path) -> bool {
        let mut now = 0;
        let differs = below(&top.join(inside)).any(|(path, found)| {
            now += 1;
            let inside = path.strip_prefix(top).unwrap_or(&path);
            self.compare(inside, &found) != Since::Same
        });
        differs
            || self
                .found
                .keys()
                .filter(|path| path.starts_with(inside))
                .count()
                != now
    }
}

/// A path and all below it that is not filled again by a tool. Links are not followed.
pub(super) fn below(path: &Path) -> impl Iterator<Item = (PathBuf, Metadata)> + use<> {
    let mut todo = vec![path.to_owned()];
    std::iter::from_fn(move || {
        loop {
            let path = todo.pop()?;
            // Gone in the meantime.
            let Ok(found) = path.symlink_metadata() else {
                continue;
            };
            if is_refilled(&path, &found) {
                continue;
            }
            if found.is_dir() {
                let entries = path.read_dir().into_iter().flatten().flatten();
                todo.extend(entries.map(|entry| entry.path()));
            }
            return Some((path, found));
        }
    })
}

/// Whether a tool makes it again when it is not there: by its usual name, or because the tool marked
/// it so. Something that is only called a cache can be data.
pub(super) fn is_refilled(path: &Path, found: &Metadata) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = name.to_lowercase();
    matches!(name.as_str(), ".git" | "__pycache__")
        || CACHES.contains(&name.as_str())
        || found.is_dir() && path.join("CACHEDIR.TAG").is_file() && !is_environment(path)
}

/// Of Python. Its programs know the folder that they are in, so it cannot be copied.
pub(super) fn is_environment(path: &Path) -> bool {
    path.join("pyvenv.cfg").is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_seen_what_is_new_changed_or_gone() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        let put = |name: &str, text: &str| {
            let path = top.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        for name in [
            "kept/same",
            "kept/other",
            "kept/gone",
            "old/a/b",
            "x/target/c",
        ] {
            put(name, "1");
        }
        put("cache/CACHEDIR.TAG", "");
        let left_out = ["kept/", "old/", "x/", "cache/", "nothing"].map(String::from);
        let noted = Untracked::of(top, &left_out);
        assert!(!noted.is_changed_in(top, Path::new("kept")));

        put("kept/other", "22");
        put("kept/new", "1");
        put("cache/new", "1");
        put("x/target/new", "1");
        std::fs::remove_file(top.join("kept/gone")).unwrap();
        std::fs::remove_dir_all(top.join("old")).unwrap();
        let since = |name: &str| {
            let found = top.join(name).symlink_metadata().unwrap();
            noted.compare(Path::new(name), &found)
        };
        assert_eq!(since("kept/same"), Since::Same);
        assert_eq!(since("kept/other"), Since::Changed);
        assert_eq!(since("kept/new"), Since::New);
        assert_eq!(noted.lost(top), [Path::new("kept/gone"), Path::new("old")]);
        assert!(noted.is_changed_in(top, Path::new("kept")));
        assert!(!noted.is_changed_in(top, Path::new("x")));
    }
}

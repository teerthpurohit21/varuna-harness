//! The workspace boundary. Every path a tool touches is resolved here.

use std::fs::File;
use std::path::{Component, Path, PathBuf};

use crate::{Error, Result};

/// Per-project runtime state directory. Gitignored.
pub const STATE_DIR: &str = ".varuna";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    root: PathBuf,
}

impl Workspace {
    /// Use exactly this directory as the root.
    pub fn at(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        let canonical = root.canonicalize().map_err(|e| {
            Error::Config(format!("workspace {} is not usable: {e}", root.display()))
        })?;
        if !canonical.is_dir() {
            return Err(Error::Config(format!(
                "workspace {} is not a directory",
                canonical.display()
            )));
        }
        Ok(Self { root: canonical })
    }

    /// Walk up from `start` to the nearest `.git`, `varuna.toml` or `.varuna`; else use `start`.
    pub fn detect(start: impl AsRef<Path>) -> Result<Self> {
        let here = Self::at(start)?;
        let home = dirs::home_dir();
        let found = here
            .root
            .ancestors()
            .take_while(|dir| Some(*dir) != home.as_deref())
            .find(|dir| {
                [".git", "varuna.toml", STATE_DIR]
                    .iter()
                    .any(|m| dir.join(m).exists())
            })
            .map(Path::to_path_buf);
        Ok(Self {
            root: found.unwrap_or(here.root),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn state_dir(&self) -> PathBuf {
        self.root.join(STATE_DIR)
    }

    /// Resolve a user- or model-supplied path. Follows symlinks on the part that exists,
    /// then refuses anything outside the root. Works for files that do not exist yet.
    pub fn resolve(&self, path: impl AsRef<Path>) -> Result<PathBuf> {
        let requested = path.as_ref();
        let outside = || {
            Error::tool(format!(
                "{} is outside the workspace {}. Use a path inside it.",
                requested.display(),
                self.root.display()
            ))
        };
        let joined = self.root.join(requested);
        let mut existing = joined.as_path();
        let mut missing = Vec::new();
        // symlink_metadata: a dangling symlink "exists" and must not be written through.
        while existing.symlink_metadata().is_err() {
            missing.push(existing.components().next_back().ok_or_else(outside)?);
            existing = existing.parent().ok_or_else(outside)?;
        }
        if missing
            .iter()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(outside());
        }
        let mut resolved = existing.canonicalize().map_err(|_| outside())?;
        resolved.extend(missing.iter().rev());
        if resolved.starts_with(&self.root) {
            Ok(resolved)
        } else {
            Err(outside())
        }
    }

    /// Home, or anything above it: copying or indexing that would take in the user's whole life.
    pub fn is_wide(&self) -> bool {
        let home = dirs::home_dir().map(|home| home.canonicalize().unwrap_or(home));
        is_wide(&self.root, home.as_deref())
    }

    /// Path relative to the root, for display.
    pub fn relative<'a>(&self, path: &'a Path) -> &'a Path {
        path.strip_prefix(&self.root).unwrap_or(path)
    }
}

/// An exclusive lock on a file. Excludes other processes and other handles in this one.
pub(crate) struct FileLock(pub(crate) File);

impl FileLock {
    /// Waits until the lock is free.
    pub(crate) fn wait(path: &Path) -> std::io::Result<Self> {
        let file = File::create(path)?;
        file.lock()?;
        Ok(Self(file))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Closing is not enough: a child forked just now shares the lock until it execs.
        let _ = self.0.unlock();
    }
}

fn is_wide(root: &Path, home: Option<&Path>) -> bool {
    root.parent().is_none() || home.is_some_and(|home| home.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_and_everything_above_it_is_wide() {
        let wide = |root| is_wide(Path::new(root), Some(Path::new("/home/me")));
        assert!(["/", "/home", "/home/me"].into_iter().all(wide));
        assert!(
            !["/home/me/project", "/home/other", "/srv/x"]
                .into_iter()
                .any(wide)
        );
    }

    #[test]
    fn refuses_escapes_and_allows_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
            std::os::unix::fs::symlink("/nope/missing", dir.path().join("dangling")).unwrap();
        }
        let ws = Workspace::at(dir.path()).unwrap();
        assert!(
            ws.resolve("src/new/deep.rs")
                .unwrap()
                .starts_with(ws.root())
        );
        assert!(ws.resolve("src/../src").is_ok());
        for bad in [
            "../x",
            "/etc/passwd",
            "link/x",
            "dangling",
            "src/nope/../../../x",
        ] {
            assert!(ws.resolve(bad).is_err(), "{bad} must be refused");
        }
    }
}

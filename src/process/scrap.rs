//! A folder for one child, which goes with all that is in it: when it is dropped, when Varuna leaves without
//! running destructors, and after a crash when the next Varuna looks.

use std::fs::File;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Its owner keeps this file locked. A free one is from a Varuna that is gone.
const OWNER: &str = "owner";
/// How often another Varuna may take a new folder for a left one, in the moment before the file is locked.
const TRIES: usize = 5;

/// Those that are in use, for an exit that runs no destructors.
static OURS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Dropping it removes the folder, so it has to be dropped after the child has ended.
#[derive(Debug)]
pub(crate) struct Scrap {
    path: PathBuf,
    owner: Option<File>,
}

impl Scrap {
    /// A private folder in `parent`, with a name that begins with `prefix` and that nobody can guess.
    pub(crate) fn new(parent: &Path, prefix: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(parent)?;
        for _ in 0..TRIES {
            let mut folder = tempfile::Builder::new();
            folder.prefix(prefix);
            #[cfg(unix)]
            folder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
            let path = folder.tempdir_in(parent)?.keep();
            ours().push(path.clone());
            let mut scrap = Self { path, owner: None };
            match own(&scrap.path) {
                Ok(owner) => scrap.owner = Some(owner),
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            }
            // It may have been removed while this waited for the lock.
            if scrap.path.join(OWNER).exists() {
                return Ok(scrap);
            }
        }
        let why = format!("a new folder in {} is gone at once", parent.display());
        Err(Error::other(why))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scrap {
    fn drop(&mut self) {
        // Windows removes no folder with an open file in it.
        self.owner = None;
        remove(&self.path);
        ours().retain(|path| *path != self.path);
    }
}

fn own(folder: &Path) -> std::io::Result<File> {
    let owner = File::create_new(folder.join(OWNER))?;
    owner.lock()?;
    Ok(owner)
}

/// What fails here is tried again by the next Varuna.
fn remove(folder: &Path) {
    // It removes a link in there and never what the link leads to.
    let _ = std::fs::remove_dir_all(folder);
}

/// For an exit that runs no destructors, after every child has been killed.
pub(super) fn clear_all() {
    let all = std::mem::take(&mut *ours());
    all.iter().for_each(|folder| remove(folder));
}

fn ours() -> MutexGuard<'static, Vec<PathBuf>> {
    OURS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Removes those in `parent` whose Varuna is gone.
pub(crate) fn clear_left(parent: &Path, prefix: &str) {
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        let is_named = entry.file_name().to_string_lossy().starts_with(prefix);
        // Not that of what a link leads to.
        let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !is_named || !is_folder {
            continue;
        }
        let folder = entry.path();
        match File::open(folder.join(OWNER)) {
            // Held until the folder is gone, so that nobody takes it for theirs meanwhile.
            Ok(owner) if owner.try_lock().is_ok() => remove(&folder),
            Ok(_) => {}
            // From one that was killed at the very start. It takes only an empty folder.
            Err(_) => drop(std::fs::remove_dir(&folder)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREFIX: &str = "varuna-";

    fn names(parent: &Path) -> Vec<String> {
        let entries = std::fs::read_dir(parent).unwrap().flatten();
        let mut names: Vec<_> = entries
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn it_is_private_and_goes_with_all_that_is_in_it() {
        let dir = tempfile::tempdir().unwrap();
        // The parent need not be there yet.
        let parent = dir.path().join("a/b");
        let scrap = Scrap::new(&parent, PREFIX).unwrap();
        let other = Scrap::new(&parent, PREFIX).unwrap();
        assert_ne!(scrap.path(), other.path());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(scrap.path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("kept"), "").unwrap();
        std::fs::create_dir(scrap.path().join("cache")).unwrap();
        // A system without the right to make links has none to follow.
        let _ = crate::workspace::symlink(&elsewhere, scrap.path().join("link"));
        drop(scrap);
        assert_eq!(names(&parent).len(), 1);
        assert!(other.path().exists());
        assert!(elsewhere.join("kept").exists());
    }

    #[test]
    fn what_a_killed_varuna_left_goes_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for folder in ["varuna-dead", "varuna-theirs", "brain", "real"] {
            std::fs::create_dir(at(folder)).unwrap();
            std::fs::write(at(folder).join("settings.json"), "{}").unwrap();
        }
        for folder in ["varuna-dead", "real"] {
            std::fs::write(at(folder).join(OWNER), "").unwrap();
        }
        std::fs::create_dir(at("varuna-unborn")).unwrap();
        std::fs::write(at("varuna-file"), "").unwrap();
        let is_linked = crate::workspace::symlink(at("real"), at("varuna-link")).is_ok();
        let running = Scrap::new(dir.path(), PREFIX).unwrap();
        clear_left(dir.path(), PREFIX);
        let running = running.path().file_name().unwrap().to_str().unwrap();
        let mut kept = vec!["brain", "real", "varuna-file", "varuna-theirs", running];
        if is_linked {
            kept.push("varuna-link");
        }
        kept.sort_unstable();
        assert_eq!(names(dir.path()), kept);
        assert!(at("real/settings.json").exists());
        clear_left(&at("nowhere"), PREFIX);
    }

    #[test]
    fn one_that_is_removed_before_it_is_locked_is_made_again() {
        let dir = tempfile::tempdir().unwrap();
        let clears = std::sync::atomic::AtomicBool::new(true);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while clears.load(std::sync::atomic::Ordering::Relaxed) {
                    clear_left(dir.path(), PREFIX);
                }
            });
            for _ in 0..50 {
                let scrap = Scrap::new(dir.path(), PREFIX);
                // Not many get through all of their tries here, and nobody clears that often.
                if let Ok(scrap) = scrap {
                    std::fs::write(scrap.path().join("settings.json"), "{}").unwrap();
                }
            }
            clears.store(false, std::sync::atomic::Ordering::Relaxed);
        });
        clear_left(dir.path(), PREFIX);
        assert!(names(dir.path()).is_empty());
    }
}

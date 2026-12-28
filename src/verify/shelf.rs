//! Where the copies of a project stand: on the disk, private to the user, and gone when nobody uses
//! them any more, also when the program that made one was killed.

use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};

use crate::workspace::{FileLock, real_path};

const NAME: &str = "varuna-before-";
const LOCK: &str = ".lock";

/// A folder for one copy. As long as it is there, its lock is held.
pub(super) struct Shelf {
    dir: PathBuf,
    lock: PathBuf,
    held: Option<FileLock>,
}

impl Shelf {
    /// Outside of `project`: many tools take rules from the folders above a file.
    pub fn new(project: &Path) -> io::Result<Self> {
        tidy()?;
        Self::within(&place()?, project)
    }

    fn within(place: &Path, project: &Path) -> io::Result<Self> {
        if place.starts_with(project) {
            let why = format!("'{}' is inside the project", place.display());
            return Err(io::Error::other(why));
        }
        // Nobody clears away a folder whose own lock is not there yet.
        let _all = FileLock::wait(&place.join(LOCK))?;
        let named = tempfile::Builder::new().prefix(NAME).tempdir_in(place)?;
        let lock = lock_of(named.path());
        let held = FileLock::if_free(&lock)?;
        Ok(Self {
            dir: named.keep(),
            lock,
            held,
        })
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Shelf {
    fn drop(&mut self) {
        // What cannot be removed now goes when the next copy is made.
        if remove(&self.dir).is_ok() {
            self.held = None;
            let _ = std::fs::remove_file(&self.lock);
        }
    }
}

/// The folder that all copies are in.
pub(super) fn place() -> io::Result<PathBuf> {
    let above = match cfg!(test) {
        true => std::env::temp_dir(),
        // Not the usual place for such things, which is memory on many computers.
        false => crate::config::user_data_dir(),
    };
    std::fs::create_dir_all(&above)?;
    let place = above.join("varuna-before");
    let mut folder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    match folder.create(&place) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    if !is_own(&place.symlink_metadata()?) {
        let why = format!("'{}' is not a private folder", place.display());
        return Err(io::Error::other(why));
    }
    real_path(place)
}

/// A folder that nobody else can put anything into.
#[cfg(unix)]
fn is_own(found: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid takes nothing and cannot fail.
    let user = unsafe { libc::geteuid() };
    found.is_dir() && found.uid() == user && found.mode() & 0o022 == 0
}

#[cfg(not(unix))]
fn is_own(found: &Metadata) -> bool {
    found.is_dir()
}

fn lock_of(dir: &Path) -> PathBuf {
    let mut name = dir.as_os_str().to_owned();
    name.push(LOCK);
    name.into()
}

/// Removes the copies of programs that are no longer there.
pub(super) fn tidy() -> io::Result<()> {
    tidy_in(&place()?)
}

fn tidy_in(place: &Path) -> io::Result<()> {
    let mut left = Vec::new();
    {
        let _all = FileLock::wait(&place.join(LOCK))?;
        for entry in place.read_dir()?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Not a link: the type is that of the entry itself.
            let is_copy = entry.file_type().is_ok_and(|kind| kind.is_dir());
            // Without a lock it is not one of ours.
            let lock = lock_of(&entry.path());
            if !is_copy || !name.starts_with(NAME) || !lock.is_file() {
                continue;
            }
            // One that is asked for its lock and does not give it is in use.
            if let Ok(Some(lock)) = FileLock::if_free(&lock) {
                left.push((entry.path(), lock));
            }
        }
    }
    for (dir, lock) in left {
        let shelf = Shelf {
            lock: lock_of(&dir),
            dir,
            held: Some(lock),
        };
        drop(shelf);
    }
    Ok(())
}

/// Never goes through a link.
pub(super) fn remove(dir: &Path) -> io::Result<()> {
    let gone = |result: io::Result<()>| match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    };
    gone(std::fs::remove_dir_all(dir)).or_else(|_| {
        open_up(dir)?;
        gone(std::fs::remove_dir_all(dir))
    })
}

/// Gives back the rights that removing it takes: Go, for one, takes them from its packages.
fn open_up(path: &Path) -> io::Result<()> {
    let found = path.symlink_metadata()?;
    // Windows does not remove a file that is read-only.
    if found.is_dir() || (cfg!(windows) && found.is_file()) {
        let mut rights = found.permissions();
        #[cfg(unix)]
        std::os::unix::fs::PermissionsExt::set_mode(&mut rights, 0o700);
        #[cfg(windows)]
        rights.set_readonly(false);
        std::fs::set_permissions(path, rights)?;
    }
    if found.is_dir() {
        for entry in path.read_dir()? {
            open_up(&entry?.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{can_link, symlink};

    #[test]
    fn what_a_killed_program_left_goes_and_nothing_else() {
        let place = tempfile::tempdir().unwrap();
        let place = place.path();
        let project = Path::new("/nowhere");
        let alive = Shelf::within(place, project).unwrap();
        std::fs::write(alive.path().join("x"), "").unwrap();
        // One whose program was killed: its lock is free, and it did not clean up.
        let dead = place.join("varuna-before-dead");
        std::fs::create_dir_all(dead.join("files")).unwrap();
        std::fs::write(lock_of(&dead), "").unwrap();
        for other in ["mine", "varuna", "varuna-before", "varuna-before-mine"] {
            std::fs::create_dir(place.join(other)).unwrap();
        }
        std::fs::write(place.join("varuna-before-file"), "").unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let link = place.join("varuna-before-link");
        if can_link() {
            symlink(elsewhere.path(), &link).unwrap();
        }

        tidy_in(place).unwrap();
        assert!(!dead.exists() && !lock_of(&dead).exists());
        assert!(alive.path().join("x").exists());
        let mine = ["mine", "varuna", "varuna-before", "varuna-before-mine"];
        for other in mine.iter().chain(&["varuna-before-file"]) {
            assert!(place.join(other).exists(), "{other}");
        }
        assert!(elsewhere.path().exists());
        assert!(!can_link() || link.symlink_metadata().is_ok());

        let (dir, lock) = (alive.path().to_owned(), alive.lock.clone());
        drop(alive);
        assert!(!dir.exists() && !lock.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_without_rights_is_removed_and_a_link_only_unlinked() {
        use std::os::unix::fs::PermissionsExt;
        let place = tempfile::tempdir().unwrap();
        let theirs = tempfile::tempdir().unwrap();
        std::fs::write(theirs.path().join("x"), "theirs").unwrap();
        let shelf = Shelf::within(place.path(), Path::new("/nowhere")).unwrap();
        let locked = shelf.path().join("a/b");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("c"), "").unwrap();
        symlink(theirs.path(), locked.join("link")).unwrap();
        let rights = std::fs::Permissions::from_mode(0o500);
        std::fs::set_permissions(&locked, rights).unwrap();
        let dir = shelf.path().to_owned();
        drop(shelf);
        assert!(!dir.exists());
        assert!(theirs.path().join("x").exists());
    }

    #[test]
    fn a_copy_is_never_made_inside_the_project() {
        let place = tempfile::tempdir().unwrap();
        let above = place.path().parent().unwrap();
        assert!(Shelf::within(place.path(), above).is_err());
    }
}

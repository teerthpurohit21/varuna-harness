//! Empty folders that a child makes while it works and that stay behind when it is killed. They are taken
//! away here, and nothing else ever is.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::workspace::real_path;

/// How long a killed child may still hold on to them. After that the next one that is looked after here
/// takes them away.
const RELEASE_LIMIT: Duration = Duration::from_millis(200);
const LOOK_EVERY: Duration = Duration::from_millis(10);

/// Those of every child that runs, for an exit that runs no destructors.
static WATCHED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Folders that were not there before the child. Dropping it removes those that are there now and empty, so
/// it has to be dropped after the child has ended.
#[derive(Default)]
pub(crate) struct Placeholders {
    folders: Vec<PathBuf>,
    /// Without one nobody cleans up after a Varuna that was killed itself.
    note: Option<Note>,
}

/// The same folders in a file, which its owner keeps locked. A free one is from a Varuna that is gone, or
/// from one whose folders another sandbox still used.
struct Note {
    /// Where the notes of all are.
    dir: PathBuf,
    path: PathBuf,
    file: File,
}

impl Placeholders {
    /// Takes away what earlier ones left behind, and notes its own in `dir`.
    pub(crate) fn noted_in(dir: &Path) -> Self {
        clear_unowned(dir);
        Self {
            folders: Vec::new(),
            // The work itself does not need it.
            note: Note::new(dir).ok(),
        }
    }

    /// These names in `folder`, as far as nothing is there yet.
    pub(crate) fn watch(&mut self, folder: &Path, names: &[&str]) {
        // One that does not exist yet has no links to follow.
        let folder = real_path(folder).unwrap_or_else(|_| folder.to_owned());
        // Another child may have made them just now. Read before the look, because it may end in between.
        let noted = self.note.as_ref().map(|note| all_noted(&note.dir));
        let noted = noted.unwrap_or_default();
        let is_missing = |path: &PathBuf| {
            let found = path.symlink_metadata();
            found.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        };
        let ours = names.iter().map(|name| folder.join(name));
        let ours = ours.filter(|path| noted.contains(path) || is_missing(path));
        let ours: Vec<_> = ours.filter(|path| !self.folders.contains(path)).collect();
        if let Some(note) = &mut self.note {
            // As in `noted_in`.
            let _ = note.add(&ours);
        }
        watched().extend(ours.iter().cloned());
        self.folders.extend(ours);
    }
}

impl Drop for Placeholders {
    fn drop(&mut self) {
        let cleared = clear(&self.folders, RELEASE_LIMIT);
        let mut watched = watched();
        for path in &self.folders {
            // Another child may watch the same one.
            if let Some(at) = watched.iter().position(|known| known == path) {
                watched.swap_remove(at);
            }
        }
        drop(watched);
        if let Some(note) = &self.note {
            clear_unowned(&note.dir);
            if cleared {
                // One that stays is read again and then has nothing to say.
                let _ = std::fs::remove_file(&note.path);
            }
        }
    }
}

impl Note {
    fn new(dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let (file, path) = tempfile::NamedTempFile::new_in(dir)?.keep()?;
        file.lock()?;
        let dir = dir.to_owned();
        Ok(Self { dir, path, file })
    }

    fn add(&mut self, folders: &[PathBuf]) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(folders)?;
        line.push(b'\n');
        self.file.write_all(&line)
    }
}

/// For an exit that runs no destructors, after every child has been killed.
pub(super) fn clear_all() {
    let all = std::mem::take(&mut *watched());
    // What another sandbox still uses is in the notes.
    clear(&all, RELEASE_LIMIT);
}

fn watched() -> MutexGuard<'static, Vec<PathBuf>> {
    WATCHED.lock().unwrap_or_else(PoisonError::into_inner)
}

fn notes(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten();
    files.map(|file| file.path())
}

fn all_noted(dir: &Path) -> Vec<PathBuf> {
    let files = notes(dir).filter_map(|path| File::open(path).ok());
    files.flat_map(|file| read(&file)).collect()
}

fn read(mut file: &File) -> Vec<PathBuf> {
    let mut text = String::new();
    // Its owner may be in the middle of a line, and what cannot be read is taken for nobody's.
    let _ = file.read_to_string(&mut text);
    let lines = text.lines().map(serde_json::from_str::<Vec<PathBuf>>);
    lines.flatten().flatten().collect()
}

/// Takes away the folders of notes without an owner.
pub(crate) fn clear_unowned(dir: &Path) {
    for path in notes(dir) {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        let folders = read(&file);
        // An empty one is just being made.
        if !folders.is_empty() && clear(&folders, Duration::ZERO) {
            // As in `drop`.
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Whether none of them is left for a later time.
fn clear(folders: &[PathBuf], patience: Duration) -> bool {
    let deadline = Instant::now() + patience;
    loop {
        let left: Vec<_> = folders.iter().filter(|path| is_still_there(path)).collect();
        if left.is_empty() {
            return true;
        }
        // The system would remove it all the same. Then the mount is gone too, and with it what protects this
        // name in a sandbox that still runs, be it another chat's or one that the user started.
        let mounts = mounts();
        let (used, free): (Vec<_>, Vec<_>) =
            (left.into_iter()).partition(|path| mounts.iter().any(|all| is_mounted(all, path)));
        for path in free {
            // It takes only an empty folder, and never a link. One with something in it is no placeholder.
            let _ = std::fs::remove_dir(path);
        }
        if used.is_empty() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(LOOK_EVERY);
    }
}

/// Whether this is a folder, and the same one. A command may have put a link in place of one above it.
fn is_still_there(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|found| found.is_dir())
        && real_path(path).is_ok_and(|real| real == path)
}

/// What each process that we may look at has mounted.
fn mounts() -> Vec<String> {
    let processes = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    let tables = processes.filter_map(|entry| std::fs::read(entry.path().join("mountinfo")).ok());
    let mut tables: Vec<_> = tables
        .map(|table| String::from_utf8_lossy(&table).into_owned())
        .collect();
    // Nearly all have the same ones.
    tables.sort_unstable();
    tables.dedup();
    tables
}

/// Whether this `mountinfo` has something mounted at `path`, which is its fifth field.
fn is_mounted(table: &str, path: &Path) -> bool {
    let path = path.to_string_lossy();
    let path = (path.replace('\\', "\\134").replace(' ', "\\040"))
        .replace('\t', "\\011")
        .replace('\n', "\\012");
    table
        .lines()
        .any(|line| line.split(' ').nth(4) == Some(path.as_str()))
}

// Windows lets nobody read a file that is locked.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn only_new_and_empty_folders_are_taken_away() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::create_dir(at("old")).unwrap();
        let mut placeholders = Placeholders::default();
        let names = ["old", "empty", "full", "file", "link", "never"];
        placeholders.watch(dir.path(), &names);
        std::fs::create_dir(at("empty")).unwrap();
        std::fs::create_dir_all(at("full/inside")).unwrap();
        std::fs::write(at("file"), "").unwrap();
        std::os::unix::fs::symlink(at("full/inside"), at("link")).unwrap();
        std::fs::create_dir(at("other")).unwrap();
        drop(placeholders);
        assert!(!at("empty").exists());
        for kept in ["old", "full/inside", "file", "other"] {
            assert!(at(kept).exists(), "{kept}");
        }
        assert!(at("link").symlink_metadata().is_ok());
        assert!(!watched().iter().any(|path| path.starts_with(dir.path())));
    }

    #[test]
    fn nothing_is_taken_away_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for folder in ["real", "elsewhere/.git"] {
            std::fs::create_dir_all(at(folder)).unwrap();
        }
        crate::workspace::symlink(at("real"), at("link")).unwrap();
        let mut placeholders = Placeholders::default();
        // Behind a link that was there from the start is the folder that the sandbox works in.
        placeholders.watch(&at("link"), &[".aws"]);
        placeholders.watch(&at("swapped"), &[".git"]);
        std::fs::create_dir(at("real/.aws")).unwrap();
        crate::workspace::symlink(at("elsewhere"), at("swapped")).unwrap();
        drop(placeholders);
        assert!(!at("real/.aws").exists());
        assert!(at("elsewhere/.git").exists());
    }

    #[test]
    fn what_a_killed_varuna_left_is_taken_away_by_the_next_one() {
        let (project, notes) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let at = |name: &str| real_path(project.path()).unwrap().join(name);
        for folder in [".git", ".codex/rules", ".aws"] {
            std::fs::create_dir_all(at(folder)).unwrap();
        }
        // The end of the last line was not written any more.
        let left = serde_json::to_string(&[at(".git"), at(".codex"), at("gone")]).unwrap();
        std::fs::write(notes.path().join("dead"), format!("{left}\n[\"/hal")).unwrap();
        let next = Placeholders::noted_in(notes.path());
        assert!(!at(".git").exists());
        assert!(at(".codex/rules").exists(), "somebody uses it");
        assert!(at(".aws").exists(), "nobody noted it");
        assert_eq!(self::notes(notes.path()).count(), 1, "only its own");
        drop(next);
        assert_eq!(self::notes(notes.path()).count(), 0);
    }

    #[test]
    fn a_folder_that_another_child_made_just_now_is_not_taken_for_the_users() {
        let (project, notes) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let git = project.path().join(".git");
        let mut first = Placeholders::noted_in(notes.path());
        first.watch(project.path(), &[".git"]);
        std::fs::create_dir(&git).unwrap();
        let mut second = Placeholders::noted_in(notes.path());
        assert!(git.exists(), "the first one still works");
        second.watch(project.path(), &[".git"]);
        drop(first);
        std::fs::create_dir(&git).unwrap();
        drop(second);
        assert!(!git.exists());
    }

    #[test]
    fn a_folder_that_a_sandbox_still_uses_is_seen() {
        let table = "638 618 0:32 / / ro,nosuid master:1 - btrfs /dev/sda rw\n\
            655 638 0:71 / /my\\040work/.git ro,nosuid - tmpfs tmpfs ro\n";
        assert!(is_mounted(table, Path::new("/my work/.git")));
        for path in ["/my work", "/my work/.git/hooks", "/my work/.aws"] {
            assert!(!is_mounted(table, Path::new(path)), "{path}");
        }
    }
}

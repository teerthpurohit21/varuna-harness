//! What Varuna keeps below `.varuna/` in a project. A clone can come with links there that lead to
//! the user's own files, so everything that writes there does it through here.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use crate::workspace::STATE_DIR;

/// An error when a part of the way to `path` is a link, from `.varuna` on. What is not there yet is
/// fine, and so is what stands elsewhere.
pub(crate) fn check(path: &Path) -> io::Result<()> {
    let mut at = PathBuf::new();
    let mut is_state = false;
    for part in path.components() {
        at.push(part);
        is_state |= part.as_os_str() == STATE_DIR;
        if !is_state {
            continue;
        }
        match at.symlink_metadata() {
            // Also a junction of Windows.
            Ok(found) if found.is_symlink() => return Err(refusal(&at)),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// `check` for everything in a folder.
pub(crate) fn check_all(dir: &Path) -> io::Result<()> {
    check(dir)?;
    let entries = match dir.read_dir() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(refusal(&entry.path()));
        }
        if kind.is_dir() {
            check_all(&entry.path())?;
        }
    }
    Ok(())
}

fn refusal(link: &Path) -> io::Error {
    io::Error::other(format!(
        "{} is a link, and one that came with a project can lead to your own files, so Varuna writes \
         nothing there. If you made it, put what it leads to in its place. If not, delete it.",
        link.display()
    ))
}

/// Makes the folder, for the user alone.
pub(crate) fn folder(path: &Path) -> io::Result<()> {
    check(path)?;
    let mut folder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    folder.recursive(true).create(path)
}

/// Writes the whole file or nothing of it, and it survives a power cut. Only the user can read it.
/// A link in its place is replaced.
pub(crate) fn write(path: &Path, content: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    folder(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(content)?;
    file.as_file().sync_all()?;
    // Windows cannot always rename onto a link.
    if path.is_symlink() {
        std::fs::remove_file(path)?;
    }
    file.persist(path).map_err(|error| error.error)?;
    sync_dir(dir)
}

pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    // Windows cannot open a directory this way.
    if cfg!(unix) {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Makes the folder and keeps what is in it out of git. The user may have another rule there.
pub(crate) fn ignored_folder(path: &Path) -> io::Result<()> {
    folder(path)?;
    let rule = path.join(".gitignore");
    match rule.symlink_metadata() {
        Ok(found) if !found.is_symlink() => Ok(()),
        _ => write(&rule, b"*\n"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::workspace::{can_link, symlink};

    /// A folder of the user's outside of the project, for a link to lead to.
    pub(crate) struct Theirs {
        dir: tempfile::TempDir,
        before: BTreeMap<PathBuf, Vec<u8>>,
    }

    impl Theirs {
        /// `None` where no link can be made.
        pub fn new() -> Option<Self> {
            let dir = can_link().then(|| tempfile::tempdir().unwrap())?;
            for (name, text) in [
                ("notes.txt", "keep"),
                ("Cargo.lock", "keep"),
                ("sub/a", "a"),
            ] {
                let file = dir.path().join(name);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, text).unwrap();
            }
            let before = content(dir.path());
            Some(Self { dir, before })
        }

        pub fn path(&self) -> &Path {
            self.dir.path()
        }

        /// Puts a link to `inside` of it at `link`, which can be a file that is not there.
        pub fn link(&self, inside: &str, link: &Path) {
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(self.path().join(inside), link).unwrap();
        }

        /// Counts what is in it now as how it was.
        pub fn settle(&mut self) {
            self.before = content(self.path());
        }

        #[track_caller]
        pub fn assert_untouched(&self, case: &str) {
            let now = content(self.path());
            let mut changed: Vec<&PathBuf> = now.keys().chain(self.before.keys()).collect();
            changed.retain(|file| now.get(*file) != self.before.get(*file));
            assert!(changed.is_empty(), "{case}: {changed:?}");
        }
    }

    /// Every file and folder below, with what is in it.
    fn content(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut all = BTreeMap::new();
        for entry in dir.read_dir().unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                all.extend(content(&path));
                all.insert(path, Vec::new());
            } else {
                all.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
        all
    }

    #[test]
    fn nothing_is_written_through_a_link_below_the_state_folder() {
        let Some(theirs) = Theirs::new() else { return };
        for link in [STATE_DIR, ".varuna/a", ".varuna/a/b"] {
            let project = tempfile::tempdir().unwrap();
            theirs.link("sub", &project.path().join(link));
            let inside = project.path().join(".varuna/a/b");
            for result in [
                check(&inside.join("file")),
                folder(&inside),
                folder(&inside.join("c")),
                write(&inside.join("file"), b"x"),
                ignored_folder(&inside),
            ] {
                let said = result.unwrap_err().to_string();
                assert!(
                    said.contains("is a link") && said.contains("delete it"),
                    "{said}"
                );
            }
            theirs.assert_untouched(link);
        }
    }

    /// Everybody may make one on Windows, unlike a link.
    #[cfg(windows)]
    #[test]
    fn a_junction_is_a_link() {
        let theirs = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let state = project.path().join(STATE_DIR);
        let mut make = std::process::Command::new("cmd");
        make.args(["/c", "mklink", "/J"])
            .arg(&state)
            .arg(theirs.path());
        assert!(make.output().unwrap().status.success());
        let said = folder(&state.join("a")).unwrap_err().to_string();
        assert!(said.contains("is a link"), "{said}");
        assert_eq!(theirs.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn a_link_in_the_place_of_a_file_is_replaced_and_not_followed() {
        let Some(theirs) = Theirs::new() else { return };
        for target in ["notes.txt", "missing"] {
            let project = tempfile::tempdir().unwrap();
            let dir = project.path().join(STATE_DIR);
            theirs.link(target, &dir.join(".gitignore"));
            assert!(check(&dir.join(".gitignore")).is_err());
            ignored_folder(&dir).unwrap();
            assert_eq!(std::fs::read(dir.join(".gitignore")).unwrap(), b"*\n");
            assert!(check(&dir.join(".gitignore")).is_ok());
            theirs.assert_untouched(target);
        }
    }

    /// The home folder is behind a link on some computers.
    #[test]
    fn a_link_above_the_project_is_none_of_our_business() {
        let Some(theirs) = Theirs::new() else { return };
        let above = tempfile::tempdir().unwrap();
        theirs.link("sub", &above.path().join("project"));
        let file = above.path().join("project/.varuna/x/file");
        write(&file, b"x").unwrap();
        assert_eq!(std::fs::read(file).unwrap(), b"x");
    }

    #[test]
    fn a_rule_of_the_user_for_the_state_folder_stays() {
        let project = tempfile::tempdir().unwrap();
        let dir = project.path().join(STATE_DIR);
        ignored_folder(&dir).unwrap();
        std::fs::write(dir.join(".gitignore"), "sessions/\n").unwrap();
        ignored_folder(&dir).unwrap();
        assert_eq!(
            std::fs::read(dir.join(".gitignore")).unwrap(),
            b"sessions/\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn what_is_new_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let project = tempfile::tempdir().unwrap();
        let file = project.path().join(".varuna/a/file");
        write(&file, b"x").unwrap();
        let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&project.path().join(".varuna/a")), 0o700);
        assert_eq!(mode(&project.path().join(STATE_DIR)), 0o700);
    }
}

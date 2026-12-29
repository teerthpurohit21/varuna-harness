//! The workspace boundary. Every path a tool touches is resolved here.

use std::borrow::Cow;
use std::fs::File;
use std::path::{Component, Path, PathBuf};

use crate::{Error, Result};

/// Per-project runtime state directory. Gitignored.
pub const STATE_DIR: &str = ".varuna";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    root: PathBuf,
    /// Where in it the user is.
    start: PathBuf,
    /// The project itself, when this is a copy of it that somebody works in.
    original: Option<PathBuf>,
}

impl Workspace {
    /// Use exactly this directory as the root.
    pub fn at(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        let canonical = real_path(root).map_err(|e| {
            Error::Config(format!("workspace {} is not usable: {e}", root.display()))
        })?;
        if !canonical.is_dir() {
            return Err(Error::Config(format!(
                "workspace {} is not a directory",
                canonical.display()
            )));
        }
        Ok(Self {
            start: canonical.clone(),
            root: canonical,
            original: None,
        })
    }

    /// This project as somebody sees it who works in a copy of it.
    pub fn copied_to(&self, copy: impl AsRef<Path>) -> Result<Self> {
        let copy = Self::at(copy)?;
        let inside = self.start.strip_prefix(&self.root).unwrap_or(Path::new(""));
        Ok(Self {
            start: copy.root.join(inside),
            original: Some(self.root.clone()),
            ..copy
        })
    }

    /// The project that this is a copy of.
    pub fn original(&self) -> Option<Self> {
        let root = self.original.clone()?;
        Some(Self {
            start: root.clone(),
            root,
            original: None,
        })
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
                is_repository(dir)
                    || ["varuna.toml", STATE_DIR]
                        .iter()
                        .any(|m| dir.join(m).exists())
            })
            .map(Path::to_path_buf);
        Ok(Self {
            root: found.unwrap_or(here.root),
            start: here.start,
            original: None,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder that the user started in: the root, or one below it.
    pub fn start(&self) -> &Path {
        &self.start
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
        if requested.components().any(is_alias) {
            return Err(Error::tool(format!(
                "Windows reads {} as another name. Use a name without a colon, and without a dot or space at its end.",
                requested.display()
            )));
        }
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
        let mut resolved = real_path(existing).map_err(|_| outside())?;
        resolved.extend(missing.iter().rev());
        if resolved.starts_with(&self.root) {
            Ok(resolved)
        } else {
            Err(outside())
        }
    }

    /// Where a path leads, also outside of here. For what is only looked at.
    pub fn place(&self, path: impl AsRef<Path>) -> PathBuf {
        let joined = self.root.join(path);
        let real = self.resolve(&joined).or_else(|_| real_path(&joined));
        // Of a file that is not there nothing more is known.
        real.unwrap_or(joined)
    }

    /// Home, or anything above it: copying or indexing that would take in the user's whole life.
    pub fn is_wide(&self) -> bool {
        holds_home(&self.root)
    }

    /// Whether a file belongs to the project: here, or where this is a copy of. What other agents do
    /// there does not.
    pub fn has(&self, path: &Path) -> bool {
        let in_original = |original: Self| {
            let real = original.resolve(path);
            real.is_ok_and(|real| !real.starts_with(original.state_dir()))
        };
        self.resolve(path).is_ok() || self.original().is_some_and(in_original)
    }

    /// Path relative to the root, for display and for the rules. In a copy, a file of the original has
    /// the name that it has there.
    pub fn relative<'a>(&self, path: &'a Path) -> Cow<'a, Path> {
        let mut roots = [Some(&self.root), self.original.as_ref()]
            .into_iter()
            .flatten();
        let inside = roots.find_map(|root| path.strip_prefix(root).ok());
        let shown = inside.unwrap_or(path);
        if cfg!(windows) {
            PathBuf::from(slashed(shown)).into()
        } else {
            shown.into()
        }
    }
}

/// Whether this is the top of a repository. A `.git` that is none is passed by, as git does it: a sandbox can
/// leave an empty one behind.
pub(crate) fn is_repository(dir: &Path) -> bool {
    let git = dir.join(".git");
    // A file in a worktree and in a submodule. `HEAD` may be a link to a branch without a commit.
    git.is_file() || git.join("HEAD").symlink_metadata().is_ok()
}

/// A path as text, with `/` on Windows too: git writes it so, and models put it into commands.
pub(crate) fn slashed(path: &Path) -> String {
    let text = path.display().to_string();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text
    }
}

/// Text in which files of the project are named from its folder.
pub(crate) fn without_root(text: &str, root: &Path) -> String {
    let short = text.replace(&format!("{}/", slashed(root)), "");
    if cfg!(windows) {
        short.replace(&format!("{}\\", root.display()), "")
    } else {
        short
    }
}

/// Where a path leads, without its links. Windows would add a prefix that git and others do not read.
pub(crate) fn real_path(path: impl AsRef<Path>) -> std::io::Result<PathBuf> {
    let real = path.as_ref().canonicalize()?;
    #[cfg(windows)]
    if let Some(text) = real.to_str() {
        if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
            return Ok(format!(r"\\{share}").into());
        }
        if let Some(plain) = text.strip_prefix(r"\\?\") {
            return Ok(plain.into());
        }
    }
    Ok(real)
}

/// Windows opens `.git` for `.git.` too, and a part of `a` for `a:b`.
fn is_alias(part: Component) -> bool {
    let Component::Normal(name) = part else {
        return false;
    };
    let name = name.to_string_lossy();
    cfg!(windows) && (name.contains(':') || name.ends_with(['.', ' ']))
}

/// Windows wants to know what the link leads to, and lets not everybody make one.
pub(crate) fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    {
        let (target, link) = (target.as_ref(), link.as_ref());
        if link.parent().unwrap_or(link).join(target).is_dir() {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
}

/// Windows' `ERROR_PRIVILEGE_NOT_HELD`.
#[cfg(test)]
const LINKS_NEED_A_RIGHT: i32 = 1314;

#[cfg(test)]
fn is_refused(error: &std::io::Error) -> bool {
    cfg!(windows) && error.raw_os_error() == Some(LINKS_NEED_A_RIGHT)
}

/// Whether a test can make a link here. Windows lets only an administrator, or anyone with
/// Developer Mode on. A test that needs a link leaves when this says no. On CI that is a failure
/// instead, so that no test is left out there unseen.
#[cfg(test)]
pub(crate) fn can_link() -> bool {
    static CAN_LINK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CAN_LINK.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        match symlink("nothing", dir.path().join("link")) {
            Ok(()) => true,
            Err(error) if is_refused(&error) && std::env::var_os("CI").is_none() => {
                use std::io::Write;
                // Not `eprintln!`: the test harness hides that when a test passes. Nothing can be
                // done if this cannot be written either.
                let _ = std::io::stderr().write_all(NO_LINKS.as_bytes());
                false
            }
            Err(error) => panic!("a test could not make a link: {error}"),
        }
    })
}

#[cfg(test)]
const NO_LINKS: &str = "\nnote: Windows made no symbolic link, so the tests that need one checked nothing. \
Turn on Developer Mode (Settings, System, For developers) or run as administrator.\n";

/// Folders and files that tools fill again on their own and that nothing else reads, in lower case.
pub(crate) const CACHES: [&str; 17] = [
    STATE_DIR,
    ".coverage",
    ".dart_tool",
    ".ds_store",
    ".eggs",
    ".gradle",
    ".hypothesis",
    ".next",
    ".nox",
    ".nyc_output",
    ".tox",
    ".turbo",
    "_build",
    "coverage",
    "deriveddata",
    "htmlcov",
    "target",
];
const CACHE_ENDS: [&str; 7] = [
    ".class",
    ".log",
    ".o",
    ".obj",
    ".pyc",
    ".tmp",
    ".tsbuildinfo",
];

/// Whether a folder or file with this name is a cache.
pub(crate) fn is_cache(name: &str) -> bool {
    let name = name.to_lowercase();
    CACHES.contains(&name.as_str())
        || name.trim_end_matches('_').ends_with("cache")
        || CACHE_ENDS.iter().any(|end| name.ends_with(end))
}

/// An exclusive lock on a file. Excludes other processes and other handles in this one.
pub(crate) struct FileLock(pub(crate) File);

impl FileLock {
    /// Waits until the lock is free.
    pub(crate) fn wait(path: &Path) -> std::io::Result<Self> {
        let file = Self::open(path)?;
        file.lock()?;
        Ok(Self(file))
    }

    /// Never emptied: a project can come with a link in its place.
    fn open(path: &Path) -> std::io::Result<File> {
        crate::state::check(path)?;
        let mut options = File::options();
        options.write(true).create(true).truncate(false).open(path)
    }

    /// `None` when somebody else has it.
    pub(crate) fn if_free(path: &Path) -> std::io::Result<Option<Self>> {
        let file = Self::open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Closing is not enough: a child forked just now shares the lock until it execs.
        let _ = self.0.unlock();
    }
}

/// Whether the user's home folder is in there, or is this one.
pub(crate) fn holds_home(folder: &Path) -> bool {
    let home = dirs::home_dir().map(|home| real_path(&home).unwrap_or(home));
    is_wide(folder, home.as_deref())
}

fn is_wide(root: &Path, home: Option<&Path>) -> bool {
    root.parent().is_none() || home.is_some_and(|home| home.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_of_the_project_begins_in_the_same_folder() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        for folder in ["app/.varuna", "app/pkg/src", "copy"] {
            std::fs::create_dir_all(top.join(folder)).unwrap();
        }
        let project = Workspace::detect(top.join("app/pkg/src")).unwrap();
        assert_eq!(project.root(), top.join("app"));
        assert_eq!(project.start(), top.join("app/pkg/src"));
        let copy = project.copied_to(top.join("copy")).unwrap();
        assert_eq!(copy.start(), top.join("copy/pkg/src"));
    }

    #[test]
    fn a_git_folder_that_is_no_repository_is_passed_by_as_git_does() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        let below = top.join("pkg/src");
        std::fs::create_dir_all(&below).unwrap();
        std::fs::create_dir(top.join(".git")).unwrap();
        std::fs::write(top.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir(top.join("pkg/.git")).unwrap();
        assert_eq!(Workspace::detect(&below).unwrap().root(), top);
        std::fs::remove_dir(top.join("pkg/.git")).unwrap();
        std::fs::write(top.join("pkg/.git"), "gitdir: ../x\n").unwrap();
        assert_eq!(Workspace::detect(&below).unwrap().root(), top.join("pkg"));
    }

    #[test]
    fn a_lock_empties_no_file_that_a_link_in_its_place_leads_to() {
        if !can_link() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (mine, lock) = (dir.path().join("mine.txt"), dir.path().join("x.lock"));
        std::fs::write(&mine, "mine").unwrap();
        symlink(&mine, &lock).unwrap();
        let held = FileLock::wait(&lock).unwrap();
        assert!(FileLock::if_free(&lock).unwrap().is_none());
        drop(held);
        assert!(FileLock::if_free(&lock).unwrap().is_some());
        assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine");
    }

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
    fn only_the_missing_right_to_link_counts_as_refused() {
        let no_right = std::io::Error::from_raw_os_error(LINKS_NEED_A_RIGHT);
        assert_eq!(is_refused(&no_right), cfg!(windows));
        assert!(!is_refused(&std::io::Error::from_raw_os_error(2)));
    }

    #[test]
    fn refuses_escapes_and_allows_new_files() {
        if !can_link() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        symlink(outside.path(), dir.path().join("link")).unwrap();
        symlink("/nope/missing", dir.path().join("dangling")).unwrap();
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

    #[cfg(windows)]
    #[test]
    fn a_second_name_for_a_file_is_refused_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "x").unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        assert!(!ws.root().to_string_lossy().starts_with(r"\\?"));
        for bad in ["a.", "a ", "a::$DATA", "a:b", ".git./config"] {
            assert!(ws.resolve(bad).is_err(), "{bad} must be refused");
        }
        let deep = ws.resolve(r"src\new.rs").unwrap();
        assert_eq!(ws.relative(&deep).display().to_string(), "src/new.rs");
    }
}

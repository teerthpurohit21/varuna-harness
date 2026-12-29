//! The files as they were before a change, or as they are now, set up apart from the project so that
//! a check can run on them.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use tokio_util::sync::CancellationToken;

use super::guard::{Guard, Rules};
use super::leads::{self, Leads, plain};
use super::shelf::{self, Shelf};
use super::untracked::{Since, Untracked, below, is_environment, is_refilled};
use crate::permissions::{Place, State, is_secret};
use crate::workspace::{FileLock, STATE_DIR, Workspace, is_cache, real_path, slashed, symlink};
use crate::{Error, Result};

/// All files of a copy together. A file system that can share the blocks of a file needs next to
/// nothing for them, others need all of it, twice for a failure that turns out to be old.
const MAX_SIZE: u64 = if cfg!(test) { 40 << 20 } else { 1 << 30 };
/// More of them hardly make it faster.
const COPIERS: usize = 4;
/// What a file counts at least, so that very many small ones are not copied either.
const MIN_COUNTED: u64 = 4 << 10;
const PACKAGES: &str = "node_modules";
const ENVIRONMENTS: [&str; 3] = [".venv", "venv", "env"];
/// Say which packages are to be installed in the folder that they are in.
const WANTED: [&str; 12] = [
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lock",
    "bun.lockb",
    "pyproject.toml",
    "requirements.txt",
    "uv.lock",
    "poetry.lock",
    "Pipfile.lock",
];

/// What a check runs in, and how that was at the start.
pub(super) struct Setting<'a> {
    pub workspace: &'a Workspace,
    pub place: &'a Place,
    pub state: &'a State,
    /// `None` when only the recorded files are meant to be compared.
    pub untracked: Option<Arc<Untracked>>,
    /// The folder of the check, from the project.
    pub dir: &'a Path,
    pub command: String,
    /// Ends the copying as well. The check then finds out by itself.
    pub cancel: &'a CancellationToken,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Files {
    Earlier,
    Present,
}

pub(super) struct Copy {
    shelf: Shelf,
    /// The top of the repository in the copy.
    files: PathBuf,
    /// The same with the present files.
    place: Place,
    /// The present folder of which the copy holds all files.
    held: PathBuf,
    build: Build,
    brought: Brought,
    /// Where the files lead to that it holds.
    pub leads: Leads,
    /// From here on a check can have changed something in it.
    ready: SystemTime,
}

/// What came along although no snapshot holds it.
#[derive(Debug, Default)]
struct Brought {
    /// Present files and folders that links in the copy lead to.
    linked: Vec<PathBuf>,
    /// Where links in the copy lead to that is not in the project.
    outside: Vec<PathBuf>,
    /// Why the first thing is not there that a check could need.
    missing: Option<String>,
}

impl Copy {
    /// Only the files that the snapshot holds, and the folder of the project in there.
    pub async fn of_recorded(setting: &Setting<'_>) -> Result<(Shelf, PathBuf)> {
        let top = setting.place.top.clone();
        let shelf = blocking(move || Ok(Shelf::new(&top)?)).await?;
        let files = shelf.path().join("files");
        std::fs::create_dir(&files)?;
        let state = setting.state;
        state
            .lay_out(setting.workspace, setting.place, &files)
            .await?;
        Ok((shelf, files.join(&setting.place.inside)))
    }

    pub async fn lay_out(setting: &Setting<'_>, which: Files) -> Result<Self> {
        let (place, state) = (setting.place, setting.state);
        let size = state.size(setting.workspace).await?;
        let Some(room) = MAX_SIZE.checked_sub(size) else {
            return Err(Error::Other("the project is too large for a copy".into()));
        };
        let top = place.top.clone();
        let shelf = blocking(move || Ok(Shelf::new(&top)?)).await?;
        let files = shelf.path().join("files");
        std::fs::create_dir(&files)?;
        // Before the files: cargo takes those that are older than its last build for built.
        let build = Build::claim(place, setting.dir, shelf.path());
        state.lay_out(setting.workspace, place, &files).await?;
        let left_out = state.left_out(setting.workspace, place).await?;
        let mut filling = Filling {
            top: place.top.clone(),
            files: files.clone(),
            which,
            untracked: setting.untracked.clone(),
            installed: Vec::new(),
            room,
            queue: Vec::new(),
            cancel: setting.cancel.clone(),
            brought: Brought::default(),
        };
        let (dir, command) = (setting.dir.to_owned(), setting.command.clone());
        let around = place.clone();
        let (brought, leads) = blocking(move || {
            let dir = around.top.join(&around.inside).join(dir);
            // Before the packages come, which are not the project's.
            let leads = leads::find(&around, &dir, &command, &filling.files)?;
            filling.fill(&left_out)?;
            Ok((filling.brought, leads))
        })
        .await?;
        let held = match state.is_of_repository() {
            true => place.top.clone(),
            false => setting.workspace.root().to_path_buf(),
        };
        Ok(Self {
            shelf,
            files,
            place: place.clone(),
            held,
            build,
            brought,
            leads,
            ready: SystemTime::now(),
        })
    }

    /// Keeps a check in the copy. `None` when this system cannot.
    pub fn guard(&self, shows_project: bool) -> io::Result<Option<Guard>> {
        let top = &self.place.top;
        // The copy's git finds what is in the files there.
        let git = [
            top.join(".git"),
            top.join(&self.place.inside).join(STATE_DIR),
        ];
        Guard::new(&Rules {
            project: top.clone(),
            shows_project,
            closed: self.brought.outside.clone(),
            readable: self.brought.linked.iter().chain(&git).cloned().collect(),
            own: vec![self.shelf.path().to_owned(), self.build.dir.clone()],
        })
    }

    /// Why the first thing is not in it that a check could need.
    pub fn missing(&self) -> Option<&str> {
        self.brought.missing.as_deref()
    }

    pub fn project(&self) -> PathBuf {
        self.files.join(&self.place.inside)
    }

    /// The folders that a path in the output of a check can begin with, the longest first.
    pub fn folders(&self) -> [PathBuf; 4] {
        let present = self.place.top.join(&self.place.inside);
        let (files, top) = (self.files.clone(), self.place.top.clone());
        [self.project(), files, present, top]
    }

    /// The path in the copy that stands for this one in the project.
    pub fn own(&self, path: &Path) -> Option<PathBuf> {
        Some(self.files.join(path.strip_prefix(&self.place.top).ok()?))
    }

    /// The first of these that a check on the copy has not made itself, as far as anybody can tell: it
    /// has when everything in the folder is new.
    pub fn unmade<'a>(&self, lost: &'a [PathBuf]) -> Option<&'a Path> {
        let is_made = |path: &PathBuf| {
            let folder = self.files.join(path);
            let entries = folder
                .parent()
                .into_iter()
                .flat_map(|folder| below(folder).skip(1));
            let mut files = entries.filter(|(_, found)| !found.is_dir()).peekable();
            files.peek().is_some()
                && files.all(|(_, found)| found.modified().is_ok_and(|at| at >= self.ready))
        };
        lost.iter()
            .find(|path| !is_made(path))
            .map(PathBuf::as_path)
    }

    /// Whether tools find files in the folders above the project that they do not find above the copy.
    pub fn is_missing_above(&self) -> bool {
        let above = self.place.top.ancestors().skip(1);
        above
            .filter(|dir| !self.files.starts_with(dir))
            .flat_map(|dir| dir.read_dir().into_iter().flatten().flatten())
            .any(|entry| {
                let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
                !is_folder || entry.file_name() == PACKAGES
            })
    }

    /// `imports` are folders that Python finds first.
    pub fn env(&self, imports: &[PathBuf]) -> Vec<(&'static str, OsString)> {
        let mut env: Vec<(&'static str, OsString)> = vec![
            ("CARGO_TARGET_DIR", self.build.dir.clone().into()),
            ("CARGO_BUILD_BUILD_DIR", self.build.dir.clone().into()),
            // It would put the copy into the environment in place of the project.
            ("UV_NO_SYNC", "1".into()),
            // Tells which files Python has loaded. Empty means that it may write them.
            ("PYTHONDONTWRITEBYTECODE", "".into()),
            ("PYTHONPYCACHEPREFIX", self.loaded().into()),
        ];
        let folders = imports
            .iter()
            .map(|folder| self.files.join(folder))
            .collect();
        for (name, first) in [("PYTHONPATH", folders), ("NODE_PATH", Vec::new())] {
            let set = std::env::var_os(name).unwrap_or_default();
            let set = std::env::split_paths(&set);
            let set = set.map(|path| self.own(&path).unwrap_or(path));
            let paths: Vec<PathBuf> = first.into_iter().chain(set).collect();
            // A folder with a `:` in its name cannot be in the list, and a check that needs it fails.
            if let (false, Ok(paths)) = (paths.is_empty(), std::env::join_paths(paths)) {
                env.push((name, paths));
            }
        }
        // Beside the project nothing can be made.
        let temporary = self.shelf.path().join("tmp");
        let is_beside = self.place.top.starts_with(std::env::temp_dir());
        if is_beside && std::fs::create_dir_all(&temporary).is_ok() {
            env.push(("TMPDIR", temporary.into()));
        }
        env
    }

    fn loaded(&self) -> PathBuf {
        self.shelf.path().join("loaded")
    }

    pub fn forget_imports(&self) -> io::Result<()> {
        shelf::remove(&self.loaded())
    }

    /// Whether Python ran in it.
    pub fn uses_python(&self) -> bool {
        self.loaded().is_dir()
    }

    /// The folders of the project that Python loaded code from although the copy holds them, from the
    /// top of the repository. An installed package can lead there.
    pub fn imports(&self) -> Vec<PathBuf> {
        let loaded = self.loaded();
        let entries = ignore::WalkBuilder::new(&loaded)
            .standard_filters(false)
            .build();
        let folders = entries.flatten().filter(|entry| has_files(entry.path()));
        let mut found: Vec<PathBuf> = folders
            .filter_map(|entry| {
                let real = Path::new("/").join(entry.path().strip_prefix(&loaded).ok()?);
                let real = real_path(real).ok()?;
                real.strip_prefix(&self.held).ok()?;
                let inside = real.strip_prefix(&self.place.top).ok()?.to_path_buf();
                let own = !inside.components().any(|part| {
                    let name = part.as_os_str().to_string_lossy();
                    is_cache(&name)
                        || ENVIRONMENTS.contains(&name.as_ref())
                        || matches!(name.as_ref(), "site-packages" | PACKAGES)
                });
                own.then(|| import_root(&self.place.top, inside))
            })
            .collect();
        found.sort();
        found.dedup();
        found
    }

    pub async fn remove(self) {
        // Dropping it cannot fail, and a panic in there has already been printed.
        let _ = tokio::task::spawn_blocking(move || drop(self)).await;
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let done = tokio::task::spawn_blocking(work).await;
    done.map_err(|e| Error::Other(format!("could not set up the files: {e}")))?
}

/// Where cargo builds the earlier files. Never where it builds the present ones: it goes by names and
/// times, so it would take one for the other.
struct Build {
    dir: PathBuf,
    _lock: Option<FileLock>,
}

impl Build {
    /// Beside what cargo has built already, so that the packages of others are built once and
    /// `cargo clean` removes it. While somebody else uses that, in `own`.
    fn claim(place: &Place, dir: &Path, own: &Path) -> Self {
        let project = place.top.join(&place.inside);
        let set = std::env::var_os("CARGO_TARGET_DIR").map(|set| project.join(set));
        let usual = [project.join(dir), project, place.top.clone()].map(|dir| dir.join("target"));
        let mut targets = set.into_iter().chain(usual);
        let shared = targets
            .find(|target| target.join("CACHEDIR.TAG").is_file())
            .and_then(|target| {
                // Without the lock it is built elsewhere, which only takes longer.
                let lock = FileLock::if_free(&target.join("varuna-before.lock")).ok()??;
                let dir = real_path(target).ok()?.join("varuna-before");
                std::fs::create_dir_all(&dir).ok()?;
                // A link in its place could lead anywhere.
                let is_folder = dir.symlink_metadata().is_ok_and(|found| found.is_dir());
                is_folder.then_some(Self {
                    dir,
                    _lock: Some(lock),
                })
            });
        shared.unwrap_or_else(|| Self {
            dir: own.join("target"),
            _lock: None,
        })
    }
}

fn has_files(dir: &Path) -> bool {
    let mut entries = dir.read_dir().into_iter().flatten().flatten();
    entries.any(|entry| entry.path().is_file())
}

/// The folder that a package is found in: the first one above it that is not a package itself.
fn import_root(root: &Path, mut dir: PathBuf) -> PathBuf {
    while root.join(&dir).join("__init__.py").is_file() && dir.pop() {}
    dir
}

/// Adds what no state holds: packages, build results, secrets. Paths begin at the top of the
/// repository. Nothing is made behind a link, wherever it leads.
struct Filling {
    top: PathBuf,
    files: PathBuf,
    which: Files,
    /// `None` when nobody noted how it was.
    untracked: Option<Arc<Untracked>>,
    /// Folders with packages that are as they were by all that is recorded about them.
    installed: Vec<PathBuf>,
    /// Bytes.
    room: u64,
    /// Files whose folders are there, and the time that each gets.
    queue: Vec<(PathBuf, Option<SystemTime>)>,
    cancel: CancellationToken,
    brought: Brought,
}

impl Filling {
    fn fill(&mut self, left_out: &[String]) -> io::Result<()> {
        let left_out: Vec<&Path> = left_out
            .iter()
            .map(|path| Path::new(path.trim_end_matches('/')))
            .collect();
        let installed = left_out.iter().filter(|path| self.is_installed(path));
        self.installed = installed.map(|path| path.to_path_buf()).collect();
        match self.which {
            Files::Present => self.replace(&left_out)?,
            Files::Earlier => self.redirect()?,
        }
        let mut sizes: Vec<(u64, &Path)> = left_out
            .iter()
            .map(|path| (size(&self.top.join(path)), *path))
            .collect();
        // What is small first, so that something large takes the room from nothing else.
        sizes.sort_unstable();
        for (size, inside) in sizes {
            let parent = inside.parent().unwrap_or(Path::new(""));
            if !self.belongs(inside) || !self.folders(parent)? {
                continue;
            }
            match self.room.checked_sub(size) {
                Some(room) => {
                    self.room = room;
                    self.bring(inside)?;
                }
                None => self.link_to(inside)?,
            }
        }
        for inside in self.copy_queued() {
            self.miss(&inside, "could not be brought along");
        }
        Ok(())
    }

    /// Those that could not be copied.
    fn copy_queued(&self) -> Vec<PathBuf> {
        let copy = |part: &[(PathBuf, Option<SystemTime>)]| -> Vec<PathBuf> {
            let failed = part.iter().filter(|(inside, time)| {
                let (from, to) = (self.top.join(inside), self.files.join(inside));
                self.cancel.is_cancelled() || copy_file(&from, &to, *time).is_err()
            });
            failed.map(|(inside, _)| inside.clone()).collect()
        };
        let size = self.queue.len().div_ceil(COPIERS).max(1);
        std::thread::scope(|scope| {
            let parts = self.queue.chunks(size);
            let parts: Vec<_> = parts.map(|part| scope.spawn(move || copy(part))).collect();
            let done = parts.into_iter().map(|part| {
                // A panic goes on to whoever asked for the copy.
                part.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            });
            done.flatten().collect()
        })
    }

    /// Has the links that git laid out lead to where they led in the project.
    fn redirect(&mut self) -> io::Result<()> {
        let links: Vec<PathBuf> = below(&self.files)
            .filter_map(|(link, found)| found.is_symlink().then_some(link))
            .collect();
        for link in links {
            let target = std::fs::read_link(&link)?;
            let inside = link.strip_prefix(&self.files).unwrap_or(&link);
            let leading = self.leading(inside, &target);
            if leading != target {
                std::fs::remove_file(&link)?;
                symlink(leading, &link)?;
            }
        }
        Ok(())
    }

    /// Puts the present files in the place of the earlier ones.
    fn replace(&mut self, left_out: &[&Path]) -> io::Result<()> {
        for entry in self.files.read_dir()? {
            let entry = entry?;
            if entry.file_name() == ".git" {
                continue;
            }
            match entry.file_type()?.is_dir() {
                true => shelf::remove(&entry.path())?,
                false => std::fs::remove_file(entry.path())?,
            }
        }
        let left_out: HashSet<&Path> = left_out.iter().copied().collect();
        let mut todo = vec![PathBuf::new()];
        while let Some(folder) = todo.pop() {
            for entry in self.top.join(&folder).read_dir()? {
                let entry = entry?;
                let inside = folder.join(entry.file_name());
                if entry.file_name() == ".git" || left_out.contains(&*inside) {
                    continue;
                }
                let found = entry.metadata()?;
                if found.is_dir() {
                    std::fs::create_dir(self.files.join(&inside))?;
                    todo.push(inside);
                } else {
                    let left = self.room.checked_sub(counted(&found));
                    self.room = left
                        .ok_or_else(|| io::Error::other("the project is too large for a copy"))?;
                    // As if git had just laid it out, like the earlier ones.
                    self.put(&inside, &found, None)?;
                }
            }
        }
        Ok(())
    }

    /// Whether these are packages, and the files that say which are the same as now. Asked while the
    /// earlier files are in the copy.
    fn is_installed(&self, inside: &Path) -> bool {
        let is_packages = inside.file_name().is_some_and(|name| name == PACKAGES);
        let folder = inside.parent().unwrap_or(inside);
        // None at either place is the same as well.
        let is_same = |name: &&str| {
            let text = |top: &Path| std::fs::read(top.join(folder).join(name)).ok();
            text(&self.files) == text(&self.top)
        };
        (is_packages || is_environment(&self.top.join(inside))) && WANTED.iter().all(is_same)
    }

    /// Whether it was there when the files of the copy were.
    fn belongs(&self, inside: &Path) -> bool {
        let Ok(found) = self.top.join(inside).symlink_metadata() else {
            return false;
        };
        self.which == Files::Present || self.since(inside, &found) != Since::New
    }

    /// Where it says how this was then.
    fn noted(&self, inside: &Path) -> Option<&Untracked> {
        self.untracked
            .as_deref()
            .filter(|noted| noted.knows(inside))
    }

    fn since(&self, inside: &Path, found: &Metadata) -> Since {
        match self.noted(inside) {
            Some(noted) => noted.compare(inside, found),
            None if self
                .installed
                .iter()
                .any(|folder| inside.starts_with(folder)) =>
            {
                Since::Same
            }
            None => Since::Changed,
        }
    }

    /// Says that it is in no copy, because nobody knows what was in it. If the check needs it, the
    /// one on the present files shows that.
    fn miss_changed(&mut self, inside: &Path) {
        let why = match self.untracked {
            Some(_) => "changed, and no snapshot holds it",
            None => "is in no commit, so nobody knows how it was",
        };
        self.miss(inside, why);
    }

    fn miss(&mut self, inside: &Path, why: &str) {
        let what = || format!("'{}' {why}", slashed(inside));
        self.brought.missing.get_or_insert_with(what);
    }

    /// Makes sure that these are folders in the copy. False when something else is in the way.
    fn folders(&mut self, inside: &Path) -> io::Result<bool> {
        let mut path = self.files.clone();
        for part in inside.components() {
            path.push(part);
            match path.symlink_metadata() {
                Ok(found) if found.is_dir() => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    std::fs::create_dir(&path)?
                }
                Err(error) => return Err(error),
                Ok(_) => {
                    self.miss(inside, "was no folder before");
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Copies it with all in it. The folder that it goes to is there.
    fn bring(&mut self, inside: &Path) -> io::Result<()> {
        let from = self.top.join(inside);
        let found = from.symlink_metadata()?;
        if is_refilled(&from, &found) || !self.belongs(inside) {
            return Ok(());
        }
        if !found.is_dir() {
            if self.since(inside, &found) == Since::Changed {
                self.miss_changed(inside);
                return Ok(());
            }
            // A tool sees that the sources are younger, and builds anew.
            return self.put(inside, &found, found.modified().ok());
        }
        if is_environment(&from) {
            return self.link_to(inside);
        }
        if !self.folders(inside)? {
            return Ok(());
        }
        let Ok(entries) = from.read_dir() else {
            self.miss(inside, "cannot be read");
            return Ok(());
        };
        for entry in entries {
            self.bring(&inside.join(entry?.file_name()))?;
        }
        Ok(())
    }

    /// One file or link, unless an earlier version of it is there. A file gets this time.
    fn put(&mut self, inside: &Path, found: &Metadata, time: Option<SystemTime>) -> io::Result<()> {
        let (from, to) = (self.top.join(inside), self.files.join(inside));
        if to.symlink_metadata().is_ok() {
            return Ok(());
        }
        let done = if found.is_symlink() {
            std::fs::read_link(&from).and_then(|target| symlink(self.leading(inside, &target), &to))
        } else if !found.is_file() {
            Err(io::Error::other("neither a file nor a folder"))
        } else if is_secret(&from) {
            // Not multiplied.
            self.brought.linked.push(from.clone());
            symlink(&from, &to)
        } else {
            self.queue.push((inside.to_owned(), time));
            Ok(())
        };
        if done.is_err() {
            self.miss(inside, "could not be brought along");
        }
        Ok(())
    }

    /// What the link at this path, which has this target in the project, leads to in the copy: its own
    /// files, or the same place outside. Nothing is written behind the latter.
    fn leading(&mut self, inside: &Path, target: &Path) -> PathBuf {
        let link = self.top.join(inside);
        let whole = plain(&link.parent().unwrap_or(&link).join(target));
        match whole.strip_prefix(&self.top) {
            Ok(_) if target.is_relative() => return target.to_owned(),
            Ok(inside) => return self.files.join(inside),
            Err(_) => {}
        }
        // One that leads to nothing has nothing behind it.
        let real = real_path(&whole).ok();
        self.brought
            .outside
            .extend(real.filter(|real| !real.starts_with(&self.top)));
        whole
    }

    /// For what is too large or cannot be moved: links to the present files, which nothing can write
    /// to from the copy.
    fn link_to(&mut self, inside: &Path) -> io::Result<()> {
        let from = self.top.join(inside);
        let is_changed = match self.noted(inside) {
            Some(noted) => noted.is_changed_in(&self.top, inside),
            None => self.since(inside, &from.symlink_metadata()?) != Since::Same,
        };
        if is_changed {
            self.miss_changed(inside);
            return Ok(());
        }
        if is_environment(&from) || !from.symlink_metadata()?.is_dir() {
            return self.link_one(inside);
        }
        // From in there a link would lead to the present files of the project.
        let is_scope = |path: &Path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with('@'))
        };
        let is_near = |path: &Path| {
            let folder = path.parent().unwrap_or(path);
            folder == from || is_scope(folder) && folder.parent() == Some(&*from)
        };
        let leads_back = |path: &Path| {
            let target = real_path(path).unwrap_or_default();
            target.starts_with(&self.top) && !target.starts_with(&from)
        };
        let mut links = below(&from).filter(|(_, found)| found.is_symlink());
        if links.any(|(path, _)| !is_near(&path) && leads_back(&path)) {
            self.miss(inside, "is too large to be copied");
            return Ok(());
        }
        if !self.folders(inside)? {
            return Ok(());
        }
        for entry in from.read_dir()? {
            let inside = inside.join(entry?.file_name());
            let path = self.top.join(&inside);
            if is_scope(&path) && self.folders(&inside)? {
                for entry in path.read_dir()? {
                    self.link_one(&inside.join(entry?.file_name()))?;
                }
            } else {
                self.link_one(&inside)?;
            }
        }
        Ok(())
    }

    fn link_one(&mut self, inside: &Path) -> io::Result<()> {
        let from = self.top.join(inside);
        let found = from.symlink_metadata()?;
        if found.is_symlink() {
            return self.put(inside, &found, None);
        }
        match symlink(&from, self.files.join(inside)) {
            Ok(()) => self.brought.linked.push(from),
            Err(_) => self.miss(inside, "could not be linked to"),
        }
        Ok(())
    }
}

/// Shares the blocks with the original where the file system can.
fn copy_file(from: &Path, to: &Path, time: Option<SystemTime>) -> io::Result<()> {
    std::fs::copy(from, to)?;
    let Some(time) = time else { return Ok(()) };
    // Unix asks who owns the file, which can be read-only. Windows wants it open for writing.
    let copy = std::fs::File::options()
        .read(true)
        .write(cfg!(windows))
        .open(to)?;
    copy.set_modified(time)
}

fn counted(found: &Metadata) -> u64 {
    found.len().max(MIN_COUNTED)
}

/// Of what would be copied.
fn size(path: &Path) -> u64 {
    if is_environment(path) {
        return 0;
    }
    below(path).map(|(_, found)| counted(&found)).sum()
}

//! The files as they were before a change, set up so that a check can run on them.

use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use tempfile::TempDir;

use super::Rung;
use super::detect::Kind;
use crate::permissions::{Place, State, is_secret};
use crate::workspace::{FileLock, STATE_DIR, Workspace, is_cache, real_path, symlink};
use crate::{Error, Result};

/// What git does not hold is copied up to this size, and linked to beyond it.
const MAX_COPIED: u64 = 20 << 20;
/// What a file counts at least, so that very many small ones are not copied either.
const MIN_COUNTED: u64 = 4 << 10;
/// What a package manager writes when it changes the packages.
const PACKAGE_RECORDS: [&str; 4] = [
    ".package-lock.json",
    ".yarn-integrity",
    ".yarn-state.yml",
    ".modules.yaml",
];
const PACKAGES: &str = "node_modules";
const ENVIRONMENTS: [&str; 3] = [".venv", "venv", "env"];

pub(super) struct Copy {
    dir: TempDir,
    /// The top of the repository in the copy.
    files: PathBuf,
    /// The same with the present files.
    place: Place,
    /// The present folder of which the copy holds all files as they were.
    earlier: PathBuf,
    build: Build,
    doubts: Doubts,
}

/// Why a problem in the copy may come from the present and not from the earlier files.
#[derive(Debug, Default, PartialEq)]
struct Doubts {
    /// Something changed that a test can read.
    data: Option<String>,
    /// Something changed that a checker reads: code or packages.
    code: Option<String>,
}

impl Doubts {
    fn add(&mut self, path: &str, what: &str, is_code: bool) {
        let why = || format!("'{path}' {what}, and no snapshot holds it");
        self.data.get_or_insert_with(why);
        if is_code {
            self.code.get_or_insert_with(why);
        }
    }
}

impl Copy {
    /// For a check in the folder `dir` of the project. What no state holds and is younger than
    /// `since` may have been different.
    pub async fn lay_out(
        workspace: &Workspace,
        place: &Place,
        state: &State,
        since: Option<SystemTime>,
        dir: &Path,
    ) -> Result<Self> {
        let folder = folder(workspace)?;
        let files = real_path(folder.path())?.join("files");
        std::fs::create_dir(&files)?;
        // Before the files: cargo takes those that are older than its last build for built.
        let build = Build::claim(place, dir, folder.path());
        state.lay_out(workspace, place, &files).await?;
        let left_out = state.left_out(workspace, place).await?;
        let (top, to) = (place.top.clone(), files.clone());
        let furnish = move || furnish(&top, &to, &left_out, since);
        let doubts = tokio::task::spawn_blocking(furnish)
            .await
            .map_err(|e| Error::Other(format!("could not set up the earlier files: {e}")))??;
        let earlier = match state.is_of_repository() {
            true => place.top.clone(),
            false => workspace.root().to_path_buf(),
        };
        Ok(Self {
            dir: folder,
            files,
            place: place.clone(),
            earlier,
            build,
            doubts,
        })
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

    pub fn doubt(&self, rung: Rung) -> Option<&str> {
        let doubt = match rung {
            Rung::Test => &self.doubts.data,
            _ => &self.doubts.code,
        };
        doubt.as_deref()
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
        if !imports.is_empty() {
            let inherited = std::env::var_os("PYTHONPATH").unwrap_or_default();
            let inherited = std::env::split_paths(&inherited);
            let folders = imports.iter().map(|folder| self.files.join(folder));
            // A folder with a `:` in its name cannot be in the list. The imports then stay as they
            // are, which is found out after the run.
            if let Ok(path) = std::env::join_paths(folders.chain(inherited)) {
                env.push(("PYTHONPATH", path));
            }
        }
        env
    }

    fn loaded(&self) -> PathBuf {
        self.dir.path().join("loaded")
    }

    pub fn forget_imports(&self) -> io::Result<()> {
        match std::fs::remove_dir_all(self.loaded()) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// The folders that Python loaded code from although the copy holds them as they were, from the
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
                real.strip_prefix(&self.earlier).ok()?;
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

/// An empty folder outside the project. Many tools take rules from the folders above a file, and
/// inside they would find those that came with the change.
fn folder(workspace: &Workspace) -> io::Result<TempDir> {
    let mut named = tempfile::Builder::new();
    named.prefix("varuna-before-");
    let outside = named.tempdir()?;
    let link = outside.path().join("link");
    if symlink(workspace.root(), &link).is_ok() {
        // Windows removes the link to a folder in another way than one to a file.
        std::fs::remove_file(&link).or_else(|_| std::fs::remove_dir(&link))?;
        return Ok(outside);
    }
    // Where Windows refuses links, packages can only be found in the folders above.
    let state = workspace.root().join(STATE_DIR);
    std::fs::create_dir_all(&state)?;
    named.tempdir_in(state)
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
                Some(Self {
                    dir: target.join("varuna-before"),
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

/// Adds what no state holds: packages, secrets, large files. Both folders are the top of the
/// repository, and `left_out` begins there.
fn furnish(
    top: &Path,
    files: &Path,
    left_out: &[String],
    since: Option<SystemTime>,
) -> io::Result<Doubts> {
    let mut doubts = Doubts::default();
    for path in left_out {
        let path = path.trim_end_matches('/');
        let (from, to) = (top.join(path), files.join(path));
        let is_environment = from.join("pyvenv.cfg").is_file();
        let mut parts = Path::new(path).iter().map(|part| part.to_string_lossy());
        if parts.any(|part| is_cache(&part)) && !is_environment {
            continue;
        }
        // Git makes an empty folder for a repository inside. One with files in it stays.
        let _ = std::fs::remove_dir(&to);
        if to.symlink_metadata().is_ok() || from.symlink_metadata().is_err() {
            continue;
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if from.ends_with(PACKAGES) {
            packages(top, files, path, since, &mut doubts)?;
            continue;
        }
        let brought = match is_environment {
            true => symlink(&from, &to),
            false => bring(&from, &to),
        };
        if brought.is_err() {
            doubts.add(path, "could not be brought along", true);
        }
        let Some(since) = since else { continue };
        if is_environment {
            if site_packages(&from).any(|dir| is_younger(&dir, since)) {
                doubts.add(path, "changed", true);
            }
            continue;
        }
        for changed in entries(&from).filter(|path| is_younger(path, since)) {
            let is_code = Kind::of_source(&changed).is_some() || changed.ends_with(PACKAGES);
            doubts.add(path, "changed", is_code);
        }
    }
    Ok(doubts)
}

/// A copy, so that a check on the earlier files writes to its own. A secret is not multiplied, and
/// what is large is linked to.
fn bring(from: &Path, to: &Path) -> io::Result<()> {
    // Not walked: what is behind it would be written over itself.
    if from.symlink_metadata()?.is_symlink() {
        return symlink(std::fs::read_link(from)?, to);
    }
    if is_secret(from) || !is_small(from) {
        return symlink(from, to);
    }
    for path in entries(from) {
        let to = match path.strip_prefix(from) {
            Ok(inside) if inside != Path::new("") => to.join(inside),
            _ => to.to_path_buf(),
        };
        let kind = path.symlink_metadata()?.file_type();
        if kind.is_dir() {
            std::fs::create_dir(&to)?;
        } else if kind.is_symlink() {
            symlink(std::fs::read_link(&path)?, &to)?;
        } else if kind.is_file() && !is_secret(&path) {
            std::fs::copy(&path, &to)?;
        } else {
            symlink(&path, &to)?;
        }
    }
    Ok(())
}

fn is_small(path: &Path) -> bool {
    let sizes = entries(path).map(|path| path.symlink_metadata().map_or(0, |found| found.len()));
    let mut room = MAX_COPIED;
    sizes.into_iter().all(|size| {
        let left = room.checked_sub(size.max(MIN_COUNTED));
        room = left.unwrap_or(0);
        left.is_some()
    })
}

/// The path and all below it, without caches and without what is in the packages of a Node project.
fn entries(path: &Path) -> impl Iterator<Item = PathBuf> {
    ignore::WalkBuilder::new(path)
        .standard_filters(false)
        .filter_entry(|entry| {
            let in_packages = entry
                .path()
                .parent()
                .is_some_and(|dir| dir.ends_with(PACKAGES));
            !in_packages && !is_cache(&entry.file_name().to_string_lossy())
        })
        .build()
        .flatten()
        .map(ignore::DirEntry::into_path)
}

/// The packages of a Node project. Those that are folders of the repository lead to the earlier ones.
fn packages(
    top: &Path,
    files: &Path,
    path: &str,
    since: Option<SystemTime>,
    doubts: &mut Doubts,
) -> io::Result<()> {
    let (from, to) = (top.join(path), files.join(path));
    let mut entries = Vec::new();
    for entry in from.read_dir()?.flatten() {
        // `@scope/name`
        let is_scope = entry.file_name().to_string_lossy().starts_with('@');
        match entry.path().read_dir().ok().filter(|_| is_scope) {
            Some(scope) => entries.extend(scope.flatten().map(|entry| entry.path())),
            None => entries.push(entry.path()),
        }
    }
    let of_repository = |entry: &PathBuf| {
        let is_link = entry
            .symlink_metadata()
            .is_ok_and(|found| found.is_symlink());
        let leads_to = real_path(entry).ok().filter(|_| is_link)?;
        let inside = leads_to.strip_prefix(top).ok()?;
        let installed = Component::Normal(PACKAGES.as_ref());
        let is_installed = inside.components().any(|part| part == installed);
        (!is_installed).then(|| files.join(inside))
    };
    let linked = if entries.iter().any(|entry| of_repository(entry).is_some()) {
        entries.iter().try_for_each(|entry| {
            let to = to.join(entry.strip_prefix(&from).unwrap_or(entry));
            std::fs::create_dir_all(to.parent().unwrap_or(files))?;
            symlink(of_repository(entry).as_ref().unwrap_or(entry), &to)
        })
    } else {
        // Without a link Node still finds them when they are in a folder above the copy.
        let is_above = from.parent().is_some_and(|dir| files.starts_with(dir));
        symlink(&from, &to).or_else(|error| if is_above { Ok(()) } else { Err(error) })
    };
    if linked.is_err() {
        doubts.add(path, "could not be linked to", true);
    }
    let records = PACKAGE_RECORDS.iter().map(|name| from.join(name));
    let mut telling: Vec<PathBuf> = records.filter(|record| record.is_file()).collect();
    if telling.is_empty() {
        telling.push(from);
    }
    if since.is_some_and(|since| telling.iter().any(|path| is_younger(path, since))) {
        doubts.add(path, "changed", true);
    }
    Ok(())
}

fn site_packages(environment: &Path) -> impl Iterator<Item = PathBuf> {
    let versions = environment.join("lib").read_dir().into_iter().flatten();
    let versions = versions.flatten().map(|version| version.path());
    versions
        .map(|version| version.join("site-packages"))
        .chain([environment.join("Lib/site-packages")])
}

/// What cannot be looked at may have changed.
fn is_younger(path: &Path, since: SystemTime) -> bool {
    match path.symlink_metadata().and_then(|found| found.modified()) {
        Ok(changed) => changed >= since,
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

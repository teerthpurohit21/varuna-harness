//! What was in a project although no snapshot holds it: packages, build results, secrets.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::history::Noted;
use crate::permissions::held::Earlier;
use crate::permissions::{Place, State};
use crate::workspace::{CACHES, Workspace, is_cache, slashed};
use crate::{Error, Result};

/// So that a turn in a very large folder does not begin with a long wait.
const MAX_ENTRIES: usize = 300_000;
/// With more of them, nothing is kept about what is in no snapshot.
const MAX_GROUPS: usize = 1000;
/// Of what is kept in memory while an agent works, in bytes.
const MAX_COPIED: u64 = 16 << 20;
/// What a file counts at least, so that very many small ones are not read either.
const MIN_COUNTED: u64 = 4 << 10;

/// How it was at one moment. The paths begin at the top of the repository.
#[derive(Debug, Default)]
pub(super) struct Untracked {
    found: HashMap<PathBuf, Stamp>,
    /// There was more than is looked at.
    pub is_cut: bool,
    /// The files and folders that git names, which all the others are in.
    groups: Vec<PathBuf>,
    /// Those that were there and of which nobody knows whether they were like this.
    unsure: Vec<PathBuf>,
}

/// What no snapshot holds, at one moment. Nothing when that could not be found out.
#[derive(Debug, Clone, Default)]
pub struct Beside(pub(super) Option<Arc<Untracked>>);

impl Beside {
    /// As it is now, when the files are as in this checkpoint.
    pub async fn now(workspace: &Workspace, checkpoint: &str) -> Self {
        let state = State::Checkpoint(checkpoint.into());
        // Whatever depends on it is unclear then, and that is said there.
        Self(Untracked::note(workspace, &state).await.ok().map(Arc::new))
    }

    /// Of a file that no snapshot had, relative to the project.
    pub(super) fn size(&self, place: &Place, file: &Path) -> Option<u64> {
        match self.0.as_ref()?.found.get(&place.inside.join(file))? {
            Stamp::File { size, .. } => Some(*size),
            Stamp::Folder => None,
        }
    }

    /// For later turns.
    pub fn noted(&self) -> Noted {
        Noted::of(self.0.as_ref().and_then(|untracked| untracked.short()))
    }

    /// What of it is not as it was at this earlier moment: files of the project, and a whole folder
    /// where many are. `None` when nobody knows.
    pub(super) fn changed_since(&self, then: &Self, place: &Place) -> Option<Vec<PathBuf>> {
        let (now, then) = (self.0.as_ref()?, then.0.as_ref()?);
        if now.is_cut || then.is_cut {
            return None;
        }
        let changed = now.changed_since(then, &place.top);
        let inside = changed
            .iter()
            .filter_map(|path| path.strip_prefix(&place.inside).ok());
        Some(inside.map(Path::to_owned).collect())
    }
}

/// How a file that no snapshot has was at an earlier moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Was {
    /// As it was when the turn began.
    There,
    Absent,
    /// It was another one then, or nobody knows.
    Unknown,
}

/// The same in short, for the events of a session: each of the groups with a number that is another
/// one when anything in there is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Unsaved(pub Vec<(String, String)>);

#[derive(Debug, Clone, PartialEq)]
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

    fn text(&self) -> String {
        match self {
            Self::Folder => "folder".into(),
            Self::File {
                size,
                modified,
                changed,
            } => {
                let at = modified.and_then(|at| at.duration_since(UNIX_EPOCH).ok());
                format!("{size} {:?} {changed:?}", at.map(|at| at.as_nanos()))
            }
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
        let groups = left_out
            .iter()
            .map(|path| path.trim_end_matches('/').into());
        let mut noted = Self {
            groups: groups.collect(),
            ..Self::default()
        };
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

    /// `None` when it is too much.
    pub fn short(&self) -> Option<Unsaved> {
        if self.is_cut {
            return None;
        }
        let mut found: Vec<(&PathBuf, &Stamp)> = self.found.iter().collect();
        found.sort_by_key(|(path, _)| *path);
        let groups = self.groups.iter().filter_map(|group| {
            // The names of one group follow each other.
            let first = found.partition_point(|(path, _)| *path < group);
            let own = found[first..].iter();
            let mut own = own
                .take_while(|(path, _)| path.starts_with(group))
                .peekable();
            // Only what a tool fills again.
            own.peek()?;
            let mut hash = Sha256::new();
            for (path, stamp) in own {
                hash.update(format!("{}\0{}\n", path.display(), stamp.text()));
            }
            let hash = hash.finalize();
            let number = hash[..8].iter().map(|byte| format!("{byte:02x}")).collect();
            Some((slashed(group), number))
        });
        let mut groups: Vec<_> = groups.collect();
        groups.sort();
        (groups.len() <= MAX_GROUPS).then_some(Unsaved(groups))
    }

    /// How it was at an earlier moment, of which this is known.
    pub fn at(&self, then: &Unsaved) -> Self {
        let now = self.short();
        let now: HashMap<&str, &str> = now
            .iter()
            .flat_map(|now| now.0.iter().map(|(name, number)| (&**name, &**number)))
            .collect();
        let is_same = |(name, number): &&(String, String)| now.get(&**name) == Some(&&**number);
        let (same, unsure): (Vec<_>, Vec<_>) = then.0.iter().partition(is_same);
        let paths = |some: Vec<&(String, String)>| -> Vec<PathBuf> {
            some.into_iter().map(|(name, _)| name.into()).collect()
        };
        let groups = paths(same);
        let is_in = |path: &Path| groups.iter().any(|group| path.starts_with(group));
        let found = self.found.iter().filter(|(path, _)| is_in(path));
        Self {
            found: found
                .map(|(path, stamp)| (path.clone(), stamp.clone()))
                .collect(),
            is_cut: self.is_cut,
            unsure: paths(unsure),
            groups,
        }
    }

    /// The same for a snapshot that holds these as well.
    pub fn without(&self, held: &[PathBuf]) -> Self {
        let mut found = self.found.clone();
        found.retain(|path, _| !held.contains(path));
        let is_split = |group: &&PathBuf| held.iter().any(|path| path.starts_with(group));
        let (split, whole): (Vec<&PathBuf>, Vec<&PathBuf>) = self.groups.iter().partition(is_split);
        let mut groups: Vec<PathBuf> = whole.into_iter().cloned().collect();
        // Git names a folder as one only as long as nothing in it is held.
        for group in split {
            let above = |path: &PathBuf| {
                let folder = path.parent();
                folder.is_some_and(|folder| {
                    folder.starts_with(group) && held.iter().any(|held| held.starts_with(folder))
                })
            };
            let is_above = |path: &PathBuf| held.iter().any(|held| held.starts_with(path));
            groups.extend(
                found
                    .keys()
                    .filter(|path| above(path) && !is_above(path))
                    .cloned(),
            );
        }
        groups.sort();
        Self {
            found,
            is_cut: self.is_cut,
            groups,
            unsure: self.unsure.clone(),
        }
    }

    fn changed_since(&self, then: &Self, top: &Path) -> Vec<PathBuf> {
        // How many files of one folder are named before the folder is.
        const NAMED: usize = 3;
        let is_same = |path: &Path| {
            // A snapshot can have it by now, although it is as it was.
            let on_disk = || Some(Stamp::of(&top.join(path).symlink_metadata().ok()?));
            let now = self.found.get(path).cloned().or_else(on_disk);
            now.as_ref() == then.found.get(path)
        };
        let is_file = |(_, stamp): &(&PathBuf, &Stamp)| **stamp != Stamp::Folder;
        let all = self.found.iter().chain(&then.found).filter(is_file);
        let changed: BTreeSet<&PathBuf> = all
            .map(|(path, _)| path)
            .filter(|path| !is_same(path))
            .collect();
        let mut groups: BTreeMap<&Path, Vec<&PathBuf>> = BTreeMap::new();
        for path in changed.into_iter().filter(|path| !is_noise(path)) {
            let mut all = self.groups.iter().chain(&then.groups);
            let group = all.find(|group| path.starts_with(group)).unwrap_or(path);
            groups.entry(group).or_default().push(path);
        }
        let named = groups
            .into_iter()
            .flat_map(|(group, paths)| match paths.len() {
                ..=NAMED => paths.into_iter().cloned().collect(),
                _ => vec![group.join("")],
            });
        named.collect()
    }

    /// How this file was. `start` is the same for the beginning of the turn.
    pub fn was(&self, top: &Path, inside: &Path, start: &Self) -> Was {
        let mut above = inside.ancestors().filter(|path| *path != Path::new(""));
        let is_passed_by = above.any(|path| {
            let path = top.join(path);
            let found = path.symlink_metadata();
            found.is_ok_and(|found| is_refilled(&path, &found))
        });
        if self.is_cut || is_passed_by || !self.knows(inside) {
            return Was::Unknown;
        }
        match self.found.get(inside) {
            None => Was::Absent,
            stamp if stamp == start.found.get(inside) => Was::There,
            Some(_) => Was::Unknown,
        }
    }

    /// Of files that nobody has changed since.
    pub fn copies(&self, place: &Place, only: Option<PathBuf>) -> Vec<Earlier> {
        let files: Vec<PathBuf> = match only {
            Some(file) => vec![place.inside.join(file)],
            // What the project is about is not deep in a folder of packages.
            None => {
                let mut files: Vec<&PathBuf> = self.found.keys().collect();
                files.sort_by_cached_key(|path| (path.components().count(), *path));
                files.into_iter().cloned().collect()
            }
        };
        let root = place.top.join(&place.inside);
        let mut room = MAX_COPIED;
        let mut copies = Vec::new();
        for file in files {
            let Some(Stamp::File { size, .. }) = self.found.get(&file) else {
                continue;
            };
            let Some(left) = room.checked_sub((*size).max(MIN_COUNTED)) else {
                continue;
            };
            let inside = file.strip_prefix(&place.inside).ok();
            let Some(copy) = inside.and_then(|path| Earlier::read(&root, path.into())) else {
                continue;
            };
            // After it was read, so that a change in between shows.
            let now = place.top.join(&file).symlink_metadata();
            if now.is_ok_and(|now| self.compare(&file, &now) == Since::Same) {
                room = left;
                copies.push(copy);
            }
        }
        copies
    }

    /// Whether it says how this was.
    pub fn knows(&self, inside: &Path) -> bool {
        !self.unsure.iter().any(|unsure| inside.starts_with(unsure))
    }

    pub fn compare(&self, inside: &Path, now: &Metadata) -> Since {
        match self.found.get(inside) {
            None => Since::New,
            Some(then) if *then == Stamp::of(now) => Since::Same,
            Some(_) => Since::Changed,
        }
    }

    pub fn had(&self, inside: &Path) -> bool {
        self.found.contains_key(inside) || !self.knows(inside)
    }

    /// What is no longer there, without what is in a folder that is gone itself.
    pub fn lost(&self, top: &Path) -> Vec<PathBuf> {
        let is_gone = |path: &Path| top.join(path).symlink_metadata().is_err();
        let mut lost: Vec<PathBuf> = self
            .found
            .keys()
            .chain(&self.unsure)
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
    let is_in_packages = path
        .parent()
        .is_some_and(|folder| folder.ends_with("node_modules"));
    let of_packages = [".cache", ".vite", ".vite-temp", ".vitest"];
    matches!(name.as_str(), ".git" | "__pycache__")
        || is_in_packages && of_packages.contains(&name.as_str())
        || CACHES.contains(&name.as_str())
        || found.is_dir() && path.join("CACHEDIR.TAG").is_file() && !is_environment(path)
}

/// What a tool writes for itself beside its work. Nobody misses it.
fn is_noise(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // Somebody may want to read a log.
    is_cache(&name) && !name.to_lowercase().ends_with(".log")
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

    #[test]
    fn what_was_noted_in_short_says_later_what_was_the_same_then() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        let put = |name: &str, text: &str| {
            let path = top.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        for name in ["same/a", "same-too", "other/a", "gone/a"] {
            put(name, "1");
        }
        let note = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|name| (*name).into()).collect();
            Untracked::of(top, &names)
        };
        let then = note(&["same/", "same-too", "other/", "gone/"])
            .short()
            .unwrap();
        assert_eq!(
            note(&["gone/", "same/", "same-too", "other/"]).short(),
            Some(then.clone())
        );

        put("other/b", "1");
        put("later/a", "1");
        std::fs::remove_dir_all(top.join("gone")).unwrap();
        let now = note(&["same/", "same-too", "other/", "later/"]);
        assert_ne!(now.short().as_ref(), Some(&then));
        let noted = now.at(&then);
        for (name, knows, since) in [
            ("same/a", true, Since::Same),
            ("same-too", true, Since::Same),
            ("later/a", true, Since::New),
            ("other/a", false, Since::New),
        ] {
            let found = top.join(name).symlink_metadata().unwrap();
            assert_eq!(noted.knows(Path::new(name)), knows, "{name}");
            assert_eq!(noted.compare(Path::new(name), &found), since, "{name}");
        }
        assert_eq!(noted.lost(top), [Path::new("gone")]);
        assert!(noted.had(Path::new("other/a")) && !noted.had(Path::new("later/a")));
    }

    fn put(top: &Path, name: &str, text: &str) {
        let path = top.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn without_a_file_the_rest_is_named_as_git_names_it_then() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        for name in ["out/a/held", "out/a/b", "out/c/d", "out/e", "x.local"] {
            put(top, name, "1");
        }
        let noted = Untracked::of(top, &["out/".into(), "x.local".into()]);
        let then = noted.short().unwrap();
        let without = noted.without(&["out/a/held".into()]);
        let groups = ["out/a/b", "out/c", "out/e", "x.local"].map(PathBuf::from);
        assert_eq!(without.groups, groups);
        assert!(!without.had(Path::new("out/a/held")) && without.had(Path::new("out/a/b")));
        // As a later look at the same files says it.
        let names = ["out/a/b", "out/c/", "out/e", "x.local"].map(String::from);
        let later = Untracked::of(top, &names);
        assert_eq!(later.short(), without.short());
        assert_ne!(later.short().unwrap(), then);
    }

    #[test]
    fn what_changed_is_named_and_a_whole_folder_where_it_is_much() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        for name in [
            "a.local",
            "b.local",
            "c.local",
            "held.local",
            "p/1",
            "p/2",
            "p/3",
            "p/4",
        ] {
            put(top, name, "1");
        }
        let all = |names: &[&str]| -> Untracked {
            let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
            Untracked::of(top, &names)
        };
        let then = all(&["a.local", "b.local", "c.local", "held.local", "p/", "q/"]);
        put(top, "a.local", "22");
        std::fs::remove_file(top.join("b.local")).unwrap();
        for name in ["p/1", "p/2", "p/3", "p/4", "q/1", "q/x.pyc", "q/2.log"] {
            put(top, name, "22");
        }
        // One of them is in a snapshot by now, and as it was.
        let now = all(&["a.local", "c.local", "p/", "q/"]);
        let changed = now.changed_since(&then, top);
        let expected = ["a.local", "b.local", "p/", "q/1", "q/2.log"].map(PathBuf::from);
        assert_eq!(changed, expected);
    }

    #[test]
    fn a_copy_is_only_made_of_a_file_that_is_still_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        for name in [
            "app/a.local",
            "app/deep/b",
            "app/.env",
            "app/c.local",
            "beside",
        ] {
            put(top, name, name);
        }
        put(top, "app/target/x", "1");
        let noted = Untracked::of(top, &["app/".into(), "beside".into()]);
        put(top, "app/c.local", "22");
        let place = Place {
            top: top.into(),
            inside: "app".into(),
        };
        let copies = noted.copies(&place, None);
        let names: Vec<&Path> = copies.iter().map(|copy| &*copy.path).collect();
        assert_eq!(names, ["a.local", "deep/b"].map(Path::new));
        assert_eq!(copies[0].content.as_deref(), Some(&b"app/a.local"[..]));
        assert!(noted.copies(&place, Some("c.local".into())).is_empty());

        let was = |name: &str| noted.was(top, Path::new(name), &noted);
        assert_eq!(was("app/a.local"), Was::There);
        assert_eq!(was("app/new"), Was::Absent);
        // Nothing is noted of what a tool fills again.
        assert_eq!(was("app/target/x"), Was::Unknown);
        let earlier = Untracked::default();
        assert_eq!(noted.was(top, Path::new("beside"), &earlier), Was::Unknown);
    }
}

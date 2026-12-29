//! Files with secrets that codex's commands must not read, by name. Its sandbox reads the whole disk otherwise.
//!
//! Codex takes patterns too, and looks for what they mean before every command. For the whole home folder that
//! costs a second or more each time, and codex refuses every command when it meets a folder that it cannot
//! read. So a pattern is for a project, and only where all of it can be read. The rest is looked up here,
//! once for each task.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use ignore::{WalkBuilder, WalkState};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::backends::agent::deny;
use crate::config::{Mode, PermissionConfig};
use crate::permissions::{Decision, Policy, is_secret, secret_patterns};
use crate::protocol::Delegation;
use crate::tools::Subject;
use crate::workspace::{Workspace, slashed};

/// So many files of one kind in a folder get a name each. A pattern costs as much time as four names.
const ALONE: usize = 4;
/// So many names cost half a second before each command.
const MAX_PLACES: usize = 500;
/// Codex passes all of them on in one argument, and Linux takes 128 KiB.
const MAX_LENGTH: usize = 80 << 10;
/// What it writes around each of them, in bytes.
const FRAME: usize = 60;
/// Files and folders that codex may search for one pattern of ours. That takes it a few milliseconds.
const QUICK: usize = 5_000;
/// Down to here everything is looked at, however long the rest takes. Most programs keep theirs there.
const NEAR: usize = 3;
/// And no deeper than this.
const FAR: usize = 32;
/// A home of 1.6 million files takes 4 s, and 1 s when the system has just read it.
const SEARCH_LIMIT: Duration = Duration::from_secs(10);
/// How codex calls the folder that it works in.
const PROJECT: &str = ":workspace_roots";

#[derive(Debug, Default)]
pub(in super::super) struct Closed {
    /// What codex's profile has to say otherwise than `deny::codex_files`, below its folder and elsewhere.
    /// `null` takes an entry out.
    here: Map<String, Value>,
    elsewhere: Map<String, Value>,
    /// What codex could read all the same, in words for the user.
    pub(in super::super) open: Option<String>,
}

impl Closed {
    /// Dropping this ends the search.
    pub(in super::super) async fn of(home: Option<PathBuf>, task: &Delegation) -> Self {
        let stop = CancellationToken::new();
        let _ends = stop.clone().drop_guard();
        let (workdir, deny) = (task.workdir.clone(), task.deny.clone());
        let search = Search {
            stop,
            until: Instant::now() + SEARCH_LIMIT,
        };
        let found =
            tokio::task::spawn_blocking(move || search.closed(home.as_deref(), &workdir, &deny));
        found.await.unwrap_or_else(|_| Self {
            open: Some("codex's commands could read files with secrets outside this project, because the search for them failed".into()),
            ..Self::default()
        })
    }

    /// Changes the `filesystem` of codex's permission profile.
    pub(super) fn add_to(&self, files: &mut Value) {
        let put = |changes: &Map<String, Value>, files: Option<&mut Map<String, Value>>| {
            let Some(files) = files else { return };
            for (name, may) in changes {
                match may {
                    Value::Null => files.remove(name),
                    may => files.insert(name.clone(), may.clone()),
                };
            }
        };
        put(&self.here, files[PROJECT].as_object_mut());
        put(&self.elsewhere, files.as_object_mut());
    }

    fn change(&mut self, entry: &Entry, name: &str, may: Value) {
        let changes = match entry.is_here {
            true => &mut self.here,
            false => &mut self.elsewhere,
        };
        changes.insert(name.into(), may);
    }
}

/// What closes something in codex's profile already.
struct Entry {
    is_here: bool,
    name: String,
    /// Of a pattern the folder that codex searches for it.
    path: PathBuf,
}

impl Entry {
    fn is_pattern(&self) -> bool {
        is_pattern(&self.name)
    }

    fn all(files: &Value, workdir: &Path, home: Option<&Path>) -> Vec<Self> {
        let entry = |is_here: bool, name: &str| {
            let path = match is_pattern(name) {
                true => searched_for(name),
                false => name,
            };
            let path = match (path.strip_prefix("~/"), home) {
                (Some(path), Some(home)) => home.join(path),
                _ => workdir.join(path),
            };
            Self {
                is_here,
                name: name.into(),
                path: real(&path),
            }
        };
        let closed = |is_here: bool, files: &Value| {
            let files = files.as_object().into_iter().flatten();
            let files = files.filter(|(_, may)| **may == "deny");
            let entries = files.map(|(name, _)| entry(is_here, name));
            entries.collect::<Vec<_>>()
        };
        let mut all = closed(true, &files[PROJECT]);
        all.extend(closed(false, files));
        all
    }
}

struct Search {
    stop: CancellationToken,
    until: Instant,
}

#[derive(Default)]
struct Found {
    files: BTreeSet<PathBuf>,
    /// Something in there cannot be read.
    is_locked: bool,
    /// There was no time for all of it, or it goes too deep.
    is_cut: bool,
}

impl Search {
    fn closed(&self, home: Option<&Path>, workdir: &Path, deny: &[String]) -> Closed {
        let home = home.map(real);
        let project = [Some(workdir), deny::copied_from(workdir)];
        let project: Vec<PathBuf> = project.into_iter().flatten().map(real).collect();
        let mut closed = Closed::default();
        let mut found = Found::default();

        let mut entries = Vec::new();
        // Elsewhere nothing is searched, and a closed folder may hold a closed file.
        if cfg!(target_os = "linux") {
            let files = deny::codex_files(deny, workdir, false);
            entries = Entry::all(&files, workdir, home.as_deref());
            let refused = |folder: &Path| self.refused(folder, &project, deny);
            found = self.without_searches(&mut entries, &mut closed, &refused);
            entries = whole_folders(entries, &mut closed, &refused);
        }
        // Whoever works in their home folder has all of it in the project.
        let is_outside = |home: &PathBuf| !project.iter().any(|folder| home.starts_with(folder));
        if let Some(home) = home.filter(|home| cfg!(unix) && is_outside(home)) {
            let below = self.below(&home, &project);
            found.files.extend(below.files);
            found.is_cut |= below.is_cut;
        }
        // Codex refuses every command when a file is closed in a folder that is closed whole.
        let is_covered = |file: &PathBuf| {
            let mut folders = entries.iter().filter(|entry| !entry.is_pattern());
            folders.any(|folder| file.starts_with(&folder.path))
        };
        found.files.retain(|file| !is_covered(file));

        let (told, left) = in_codex_words(found.files, &project);
        let told = told.into_iter().map(|name| (name, json!("deny")));
        closed.elsewhere.extend(told);
        closed.open = what_is_open(left, found.is_cut);
        closed
    }

    /// Takes out the patterns for which codex would search a folder that cannot be read. Returns the files
    /// that they mean.
    fn without_searches(
        &self,
        entries: &mut Vec<Entry>,
        closed: &mut Closed,
        refused: &dyn Fn(&Path) -> Found,
    ) -> Found {
        let mut found = Found::default();
        // Several patterns are for one folder.
        let mut searched: BTreeMap<PathBuf, bool> = BTreeMap::new();
        entries.retain_mut(|entry| {
            if !entry.is_pattern() {
                return true;
            }
            let is_locked = *searched.entry(entry.path.clone()).or_insert_with(|| {
                let all = self.walk(&entry.path, &[], FAR, &|_| false);
                found.is_cut |= all.is_cut;
                all.is_locked
            });
            if !is_locked {
                return true;
            }
            closed.change(entry, &entry.name, Value::Null);
            let folder = entry.name.strip_suffix("/**").map(String::from);
            let Some(folder) = folder.filter(|folder| !is_pattern(folder)) else {
                return false;
            };
            closed.change(entry, &folder, json!("deny"));
            entry.name = folder;
            true
        });
        for (folder, _) in searched.iter().filter(|(_, is_locked)| **is_locked) {
            let below = refused(folder);
            found.files.extend(below.files);
            found.is_cut |= below.is_cut;
        }
        found
    }

    /// What nobody may read in a folder, by its name or by a rule of the user.
    fn refused(&self, folder: &Path, project: &[PathBuf], deny: &[String]) -> Found {
        // A rule is for the project's own folder as well as for the copy of it.
        let holds = |root: &&PathBuf| folder.starts_with(root);
        let root = project.iter().find(holds).or(project.first());
        let Some(Ok(workspace)) = root.map(Workspace::at) else {
            return Found {
                is_cut: true,
                ..Found::default()
            };
        };
        let rules = PermissionConfig {
            deny: deny.to_vec(),
            ..PermissionConfig::default()
        };
        let policy = Policy::new(Mode::Ask, rules, false);
        let is_refused = |path: &Path| {
            let read = [Subject::Read(path.to_owned())];
            matches!(policy.decide("read", &read, &workspace), Decision::Deny(_))
        };
        self.walk(folder, &[], FAR, &is_refused)
    }

    /// Every file in the home folder that has the name of a secret, also when only a link to it has one.
    fn below(&self, home: &Path, project: &[PathBuf]) -> Found {
        let is_secret = |path: &Path| path.strip_prefix(home).is_ok_and(is_secret);
        let near = self.walk(home, project, NEAR, &is_secret);
        let mut found = self.walk(home, project, FAR, &is_secret);
        found.files.extend(near.files);
        let (links, mut files): (BTreeSet<_>, BTreeSet<_>) =
            found.files.into_iter().partition(|file| file.is_symlink());
        for link in links {
            // One that leads nowhere opens nothing.
            let Ok(target) = link.canonicalize() else {
                continue;
            };
            let holds = |folder: &Path| folder.starts_with(&target);
            if !target.is_dir() {
                files.insert(target);
            } else if !holds(home) && !project.iter().any(|folder| holds(folder)) {
                let linked = self.walk(&target, project, FAR, &|path| !path.is_symlink());
                files.extend(linked.files);
                found.is_cut |= linked.is_cut;
            }
        }
        Found { files, ..found }
    }

    /// The files in a folder for which `closes` says yes, on the same disk and without following links.
    fn walk(
        &self,
        folder: &Path,
        skip: &[PathBuf],
        depth: usize,
        closes: &(dyn Fn(&Path) -> bool + Sync),
    ) -> Found {
        let files = Mutex::new(BTreeSet::new());
        let (is_locked, is_cut) = (AtomicBool::new(false), AtomicBool::new(false));
        let skip = skip.to_vec();
        let mut walk = WalkBuilder::new(folder);
        walk.standard_filters(false)
            .same_file_system(true)
            .max_depth(Some(depth))
            .filter_entry(move |entry| !skip.iter().any(|folder| entry.path() == folder));
        walk.build_parallel().run(|| {
            Box::new(|entry| {
                if self.stop.is_cancelled() || Instant::now() >= self.until {
                    is_cut.store(true, Relaxed);
                    return WalkState::Quit;
                }
                match entry {
                    Ok(entry) => {
                        let is_folder = entry.file_type().is_some_and(|kind| kind.is_dir());
                        if is_folder && entry.depth() == depth {
                            is_cut.store(true, Relaxed);
                        }
                        if !is_folder && closes(entry.path()) {
                            let mut files = files.lock().unwrap_or_else(PoisonError::into_inner);
                            files.insert(entry.into_path());
                        }
                    }
                    Err(error) => {
                        let is_gone = |e: &std::io::Error| e.kind() == ErrorKind::NotFound;
                        if !error.io_error().is_some_and(is_gone) {
                            is_locked.store(true, Relaxed);
                        }
                    }
                }
                WalkState::Continue
            })
        });
        Found {
            files: files.into_inner().unwrap_or_else(PoisonError::into_inner),
            is_locked: is_locked.into_inner(),
            is_cut: is_cut.into_inner(),
        }
    }
}

/// Codex refuses every command when one of its patterns finds a file in a folder that is closed whole. Such a
/// folder becomes one that is only read, with every file in it closed. Returns what stays as it was, without
/// what lies in a closed folder anyway.
fn whole_folders(
    entries: Vec<Entry>,
    closed: &mut Closed,
    refused: &dyn Fn(&Path) -> Found,
) -> Vec<Entry> {
    let (patterns, places): (Vec<_>, Vec<_>) = entries.into_iter().partition(Entry::is_pattern);
    let is_searched = |path: &Path| patterns.iter().any(|entry| path.starts_with(&entry.path));
    let (opened, mut kept): (Vec<_>, Vec<_>) = places.into_iter().partition(|entry| {
        entry.path.is_dir() && is_searched(&entry.path) && !refused(&entry.path).files.is_empty()
    });
    for entry in opened {
        closed.change(&entry, &entry.name, json!("read"));
        closed.change(&entry, &format!("{}/**", entry.name), json!("deny"));
    }
    let folders: Vec<PathBuf> = kept.iter().map(|entry| entry.path.clone()).collect();
    kept.extend(patterns);
    kept.retain(|entry| {
        let holds = |folder: &PathBuf| {
            entry.path.starts_with(folder) && (entry.is_pattern() || entry.path != *folder)
        };
        let is_covered = folders.iter().any(holds);
        if is_covered {
            closed.change(entry, &entry.name, Value::Null);
        }
        !is_covered
    });
    kept
}

/// In words for the user, without the names: everybody who looks at the screen reads them.
fn what_is_open(left: usize, is_cut: bool) -> Option<String> {
    let files = match (left, is_cut) {
        (0, false) => return None,
        (0, true) => "some files".into(),
        (1, _) => "1 file".into(),
        (left, _) => format!("{left} files"),
    };
    let mut why = Vec::new();
    if left > 0 {
        why.push(format!(
            "it takes at most {MAX_PLACES} names, and none that make it search a large folder first"
        ));
    }
    if is_cut {
        let limit = SEARCH_LIMIT.as_secs();
        why.push(format!("Varuna looks for them no longer than {limit} seconds and no deeper than {FAR} folders, so there may be more"));
    }
    let why = why.join("; ");
    Some(format!(
        "codex's commands could read {files} named like secrets: {why}"
    ))
}

/// As many as codex can be told, those in the project first and then the near ones, and the number of the
/// other files.
fn in_codex_words(files: BTreeSet<PathBuf>, project: &[PathBuf]) -> (Vec<String>, usize) {
    let mut kinds: BTreeMap<(PathBuf, Option<String>), Vec<PathBuf>> = BTreeMap::new();
    for file in files {
        let folder = file.parent().unwrap_or(&file).to_owned();
        let ending = file.extension().and_then(|ending| ending.to_str());
        let ending = ending.filter(|ending| is_kind(ending)).map(String::from);
        kinds.entry((folder, ending)).or_default().push(file);
    }
    let mut places: Vec<Place> = Vec::new();
    for ((folder, ending), files) in kinds {
        let is_outside = !project.iter().any(|root| folder.starts_with(root));
        let place = |name: String, files: usize| Place {
            order: (is_outside, folder.components().count()),
            name,
            files,
        };
        match ending {
            Some(ending) if files.len() > ALONE && is_quick(&folder) => {
                let folder = deny::literal(&slashed(&folder));
                places.push(place(format!("{folder}/*.{ending}"), files.len()));
            }
            _ => {
                let names = files.iter().map(|file| deny::literal(&slashed(file)));
                places.extend(names.map(|name| place(name, 1)));
            }
        }
    }
    // For a folder with a bracket in its name codex searches the one above, which can be the whole home.
    let is_quick =
        |place: &Place| !is_pattern(&place.name) || is_quick(Path::new(searched_for(&place.name)));
    let (mut told, mut left): (Vec<_>, Vec<_>) = places.into_iter().partition(is_quick);
    told.sort_by_key(|place| place.order);
    let mut length = 0;
    let fits = |place: &&Place| {
        length += place.name.len() + FRAME;
        length <= MAX_LENGTH
    };
    let fitting = told.iter().take(MAX_PLACES).take_while(fits).count();
    left.extend(told.split_off(fitting));

    let left = left.iter().map(|place| place.files).sum();
    (told.into_iter().map(|place| place.name).collect(), left)
}

struct Place {
    order: (bool, usize),
    name: String,
    files: usize,
}

fn is_pattern(name: &str) -> bool {
    name.contains(['*', '?', '['])
}

/// The folder that codex searches for a pattern: all before the first letter that means something.
fn searched_for(pattern: &str) -> &str {
    let start = pattern.find(['*', '?', '[', '\\']).unwrap_or(pattern.len());
    pattern[..start]
        .rfind('/')
        .map_or("", |end| &pattern[..=end])
}

/// Whether codex can search a folder before every command without anybody noticing.
fn is_quick(folder: &Path) -> bool {
    let mut all = WalkBuilder::new(folder);
    let mut all = all
        .standard_filters(false)
        .build()
        .take(QUICK + 1)
        .enumerate();
    all.all(|(at, entry)| entry.is_ok() && at < QUICK)
}

/// Whether every file with this ending counts as a secret.
fn is_kind(ending: &str) -> bool {
    secret_patterns().any(|name| name.strip_prefix("*.") == Some(ending))
}

fn real(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

#[cfg(test)]
#[path = "closed_tests.rs"]
mod tests;

//! What codex's permission profile says about files beyond the rules of the user.
//!
//! Codex's own profiles let a command read the whole disk. Ours names what is open, and everything else, such
//! as `~/.ssh` and the project next door, is not there for a command. So nothing private has to be named.
//! Codex can also be told what to close, but it writes those names into each request to its provider unless
//! it is told not to, and it looks for what a pattern means before every command.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use globset::{GlobBuilder, GlobSetBuilder};
use ignore::{WalkBuilder, WalkState};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::open::{self, Home};
use crate::backends::agent::deny;
use crate::config::{Mode, PermissionConfig};
use crate::permissions::{Consent, Decision, Policy};
use crate::protocol::Delegation;
use crate::tools::Subject;
use crate::vcs::git;
use crate::workspace::{Workspace, real_path, slashed};

/// So many names cost half a second before each command.
const MAX_PLACES: usize = 500;
/// Codex passes all of them on in one argument, and Linux takes 128 KiB.
const MAX_LENGTH: usize = 80 << 10;
/// What it writes around each of them, in bytes.
const FRAME: usize = 60;
/// How far down a folder is looked through that codex would search as well.
const DEEP: usize = 32;
const SEARCH_LIMIT: Duration = Duration::from_secs(10);
/// For a folder that codex asks for, before the user hears of it.
const LOOK_LIMIT: Duration = Duration::from_secs(3);
/// Why codex does not get a folder. The user reads this and so does codex's model, so it says nothing about what
/// is in there.
const STAYS_CLOSED: &str = "It holds files that stay closed, and in there codex cannot be kept from them. A smaller folder in it can be asked for.";
const TOO_LARGE: &str = "It is too large to look for files with secrets first. A smaller folder in it can be asked for.";
pub(super) const BREAKS_ALL: &str = "This account cannot write there, and with it codex's sandbox would run no command at all any more. The folder that the work needs can be asked for.";
pub(super) const IS_LINK: &str = "The way to it is a link or has a `..`, and a link can lead somewhere else later. The folder that it leads to can be asked for by its own path.";
pub(super) const IS_IN_OPEN: &str = "The folder around it is open for writing already, so what a yes opens could be swapped afterwards. A single command that needs more can be asked for.";
pub(super) const HAS_OPEN: &str = "A folder in it is open for writing already and could be swapped afterwards. The other folders in it can be asked for one by one.";
/// How codex calls the folder that it works in.
pub(super) const PROJECT: &str = ":workspace_roots";

/// The changes to `deny::codex_files`, below codex's folder and elsewhere. `null` takes an entry out.
#[derive(Debug, Default)]
pub(in super::super) struct Files {
    /// What the commands may read outside the project.
    open: Vec<String>,
    here: Map<String, Value>,
    elsewhere: Map<String, Value>,
    /// What codex could read in the project against the rules, in words for the user.
    pub(in super::super) left_open: Option<String>,
    /// Why git's own folder stays closed, in words for the user.
    pub(in super::super) without_git: Option<String>,
}

impl Files {
    /// Dropping this ends the search.
    pub(in super::super) async fn of(home: Home, program: PathBuf, task: &Delegation) -> Self {
        let around = around(&task.workdir, home.user.as_deref()).await;
        let stop = CancellationToken::new();
        let _ends = stop.clone().drop_guard();
        let (workdir, deny) = (task.workdir.clone(), task.deny.clone());
        let search = Search {
            stop,
            until: Instant::now() + SEARCH_LIMIT,
        };
        let found = tokio::task::spawn_blocking(move || {
            search.files(&home, &program, &workdir, &deny, &around)
        });
        found.await.unwrap_or_else(|_| Self {
            left_open: Some("codex may be able to read files that a rule closes, because Varuna could not look through the project".into()),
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
        for name in &self.open {
            files[name] = json!("read");
        }
    }

    /// The same without a name of what the user has closed.
    pub(super) fn without_names(&self) -> Self {
        let taken_out = |changes: &Map<String, Value>| {
            let changes = changes.iter().filter(|(_, may)| may.is_null());
            changes
                .map(|(name, may)| (name.clone(), may.clone()))
                .collect()
        };
        Self {
            open: self.open.clone(),
            here: taken_out(&self.here),
            elsewhere: taken_out(&self.elsewhere),
            left_open: None,
            without_git: None,
        }
    }

    fn change(&mut self, entry: &Entry, name: &str, may: Value) {
        let changes = match entry.is_here {
            true => &mut self.here,
            false => &mut self.elsewhere,
        };
        changes.insert(name.into(), may);
    }
}

/// Patterns for what stays closed in a folder that codex asks for. They are the same for every folder, so codex
/// may hear them. `Err` when they would leave something open that a rule or its name closes. Dropping this ends
/// the search.
pub(super) async fn closed_in(
    folder: &Path,
    consent: &Consent,
) -> Result<Vec<String>, &'static str> {
    if !is_told(folder) {
        return Err(STAYS_CLOSED);
    }
    let stop = CancellationToken::new();
    let _ends = stop.clone().drop_guard();
    let search = Search {
        stop,
        until: Instant::now() + LOOK_LIMIT,
    };
    let root = consent.workspace.root();
    let project = [Some(root), deny::copied_from(root)];
    let project: Vec<PathBuf> = project.into_iter().flatten().map(real).collect();
    let (within, deny) = (folder.to_owned(), consent.policy.rules.deny.clone());
    let found = tokio::task::spawn_blocking(move || search.refused(&within, &project, &deny)).await;
    let found = found.map_err(|_| TOO_LARGE)?;
    if found.is_cut {
        return Err(TOO_LARGE);
    }
    if found.is_locked && cfg!(target_os = "linux") {
        // There it refuses every command that comes after a pattern.
        return match found.files.is_empty() {
            true => Ok(Vec::new()),
            false => Err(STAYS_CLOSED),
        };
    }
    let folder = deny::literal(&slashed(folder));
    let patterns: Vec<String> = deny::secrets()
        .map(|file| format!("{folder}/**/{file}"))
        .collect();
    let mut closed = GlobSetBuilder::new();
    for pattern in &patterns {
        let glob = GlobBuilder::new(pattern).literal_separator(true).build();
        closed.add(glob.map_err(|_| STAYS_CLOSED)?);
    }
    let closed = closed.build().map_err(|_| STAYS_CLOSED)?;
    match found.files.iter().all(|file| closed.is_match(file)) {
        true => Ok(patterns),
        false => Err(STAYS_CLOSED),
    }
}

/// Whether codex can work on once it may write in this folder. On Linux its sandbox makes what `apart` clears
/// away there before each command, and where it cannot, it runs none any more.
#[cfg(target_os = "linux")]
pub(super) fn can_be_written(folder: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    if !folder.is_dir() {
        return true;
    }
    let Ok(name) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: the name ends with a zero and lives until the call is over.
    unsafe { libc::access(name.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn can_be_written(_: &Path) -> bool {
    true
}

/// What belongs to a project and lies outside its folder.
#[derive(Default)]
struct Around {
    /// The folder that it is a part or a copy of. A copy uses its `node_modules`.
    whole: Option<PathBuf>,
    /// Git's own folder, when the project is one of several work folders.
    git: Option<PathBuf>,
    without_git: Option<String>,
}

async fn around(workdir: &Path, home: Option<&Path>) -> Around {
    // A folder that came with a `.git` of its own must not open any other to codex.
    let (found, without_git) = match git::Checkout::of(workdir).await {
        Ok(found) => (found, None),
        Err(why) => (None, Some(format!("codex cannot use git here: {why}"))),
    };
    let (top, git) = found.map(|found| (found.top, found.common)).unzip();
    let whole = deny::copied_from(workdir).map(real).or(top);
    let (workdir, home) = (real(workdir), home.map(real));
    // Some keep their whole home folder in git.
    let is_wide = |folder: &PathBuf| {
        folder.parent().is_none() || home.as_ref().is_some_and(|home| home.starts_with(folder))
    };
    let whole = whole.filter(|top| *top != workdir && !is_wide(top));
    let is_open = |git: &PathBuf| {
        let mut open = [Some(&workdir), whole.as_ref()].into_iter().flatten();
        open.any(|folder| git.starts_with(folder))
    };
    let of_home = |git: &PathBuf| git.parent().is_none_or(|top| is_wide(&top.to_owned()));
    let git = git.filter(|git| !is_open(git) && !of_home(git));
    Around {
        whole,
        git,
        without_git,
    }
}

/// What closes something in codex's profile already.
struct Entry {
    is_here: bool,
    name: String,
    /// Of a pattern the folder that codex searches for it.
    path: PathBuf,
    /// The folder or file of which nothing is left open.
    whole: Option<PathBuf>,
}

impl Entry {
    fn is_pattern(&self) -> bool {
        is_pattern(&self.name)
    }

    fn all(files: &Value, workdir: &Path, home: Option<&Path>) -> Vec<Self> {
        let place = |path: &str| match (path.strip_prefix("~/"), home) {
            (Some(path), Some(home)) => real(home.join(path)),
            _ => real(workdir.join(path)),
        };
        let entry = |is_here: bool, name: &str| {
            let whole = without_choices(name.strip_suffix("/**").unwrap_or(name));
            let path = match is_pattern(name) {
                true => searched_for(name),
                false => name,
            };
            Self {
                is_here,
                name: name.into(),
                path: place(path),
                whole: (!is_pattern(&whole)).then(|| place(&whole)),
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
    fn files(
        &self,
        home: &Home,
        program: &Path,
        workdir: &Path,
        deny: &[String],
        around: &Around,
    ) -> Files {
        let user = home.user.as_deref().map(real);
        let mut files = Files {
            without_git: around.without_git.clone(),
            ..Files::default()
        };
        let mut named = deny::codex_files(deny, workdir, false);

        let whole = around.whole.as_deref().filter(|top| is_told(top));
        if let Some(whole) = whole.filter(|_| deny::copied_from(workdir).is_none()) {
            let whole = deny::literal(&slashed(whole));
            for file in deny::secrets() {
                let name = format!("{whole}/**/{file}");
                files.elsewhere.insert(name, json!("deny"));
            }
        }
        files.add_to(&mut named);

        let mut entries = Entry::all(&named, workdir, user.as_deref());
        let mut open = open::tools(home, program, &real(workdir));
        open.retain(|name| {
            let path = match (name.strip_prefix("~/"), &user) {
                (Some(path), Some(user)) => real(user.join(path)),
                _ => real(name),
            };
            let mut closed = entries.iter().filter_map(|entry| entry.whole.as_ref());
            !closed.any(|whole| path.starts_with(whole))
        });
        let more = [whole, around.git.as_deref().filter(|git| is_told(git))];
        open.extend(more.into_iter().flatten().map(slashed));
        files.open = open;

        // Elsewhere nothing is searched, and a closed folder may hold a closed file.
        if cfg!(target_os = "linux") {
            let project = [Some(workdir), deny::copied_from(workdir)];
            let project: Vec<PathBuf> = project.into_iter().flatten().map(real).collect();
            let refused = |folder: &Path| self.refused(folder, &project, deny);
            // For a pattern in a folder with a bracket in its name codex sees nothing of that folder.
            let is_odd = |entry: &Entry| entry.is_here && !is_told(workdir);
            let mut found = self.without_searches(&mut entries, &mut files, &is_odd, &refused);
            entries = whole_folders(entries, &mut files, &refused);
            // Codex refuses every command when a file is closed in a folder that is closed whole.
            let is_covered = |file: &PathBuf| {
                let mut folders = entries.iter().filter(|entry| !entry.is_pattern());
                folders.any(|folder| file.starts_with(&folder.path))
            };
            found.files.retain(|file| !is_covered(file));
            let (here, elsewhere, left) = in_codex_words(&found.files, &real(workdir));
            let closed = |names: Vec<String>| names.into_iter().map(|name| (name, json!("deny")));
            files.here.extend(closed(here));
            files.elsewhere.extend(closed(elsewhere));
            files.left_open = what_is_open(left, found.is_cut);
        }
        files
    }

    /// Takes out the patterns that codex cannot look up: the `odd` ones, and those for a folder that cannot
    /// be read. Returns the files that they mean.
    fn without_searches(
        &self,
        entries: &mut Vec<Entry>,
        files: &mut Files,
        is_odd: &dyn Fn(&Entry) -> bool,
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
                let all = self.walk(&entry.path, &|_| false);
                found.is_cut |= all.is_cut;
                all.is_locked || is_odd(entry)
            });
            if !is_locked {
                return true;
            }
            files.change(entry, &entry.name, Value::Null);
            let folder = entry.name.strip_suffix("/**").map(String::from);
            let Some(folder) = folder.filter(|folder| !is_pattern(folder)) else {
                return false;
            };
            files.change(entry, &folder, json!("deny"));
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
        self.walk(folder, &is_refused)
    }

    /// The files in a folder for which `closes` says yes, on the same disk and without following links.
    fn walk(&self, folder: &Path, closes: &(dyn Fn(&Path) -> bool + Sync)) -> Found {
        let files = Mutex::new(BTreeSet::new());
        let (is_locked, is_cut) = (AtomicBool::new(false), AtomicBool::new(false));
        let mut walk = WalkBuilder::new(folder);
        walk.standard_filters(false)
            .same_file_system(true)
            .max_depth(Some(DEEP));
        walk.build_parallel().run(|| {
            Box::new(|entry| {
                if self.stop.is_cancelled() || Instant::now() >= self.until {
                    is_cut.store(true, Relaxed);
                    return WalkState::Quit;
                }
                match entry {
                    Ok(entry) => {
                        let is_folder = entry.file_type().is_some_and(|kind| kind.is_dir());
                        if is_folder && entry.depth() == DEEP {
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
    files: &mut Files,
    refused: &dyn Fn(&Path) -> Found,
) -> Vec<Entry> {
    let (patterns, places): (Vec<_>, Vec<_>) = entries.into_iter().partition(Entry::is_pattern);
    let is_searched = |path: &Path| patterns.iter().any(|entry| path.starts_with(&entry.path));
    let (opened, mut kept): (Vec<_>, Vec<_>) = places.into_iter().partition(|entry| {
        entry.path.is_dir() && is_searched(&entry.path) && !refused(&entry.path).files.is_empty()
    });
    for entry in opened {
        files.change(&entry, &entry.name, json!("read"));
        files.change(&entry, &format!("{}/**", entry.name), json!("deny"));
    }
    let folders: Vec<PathBuf> = kept.iter().map(|entry| entry.path.clone()).collect();
    kept.extend(patterns);
    kept.retain(|entry| {
        let holds = |folder: &PathBuf| {
            entry.path.starts_with(folder) && (entry.is_pattern() || entry.path != *folder)
        };
        let is_covered = folders.iter().any(holds);
        if is_covered {
            files.change(entry, &entry.name, Value::Null);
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
            "it takes at most {MAX_PLACES} names, and none with a bracket"
        ));
    }
    if is_cut {
        let limit = SEARCH_LIMIT.as_secs();
        why.push(format!("Varuna looks for them no longer than {limit} seconds and no deeper than {DEEP} folders, so there may be more"));
    }
    let why = why.join("; ");
    Some(format!(
        "codex cannot look for the closed files in this project itself, so Varuna gives it their names. Its commands could read {files} that it was not told: {why}"
    ))
}

/// As many as codex can be told, the near ones first: by their names in the project, by their whole names,
/// and the number of the others.
fn in_codex_words(files: &BTreeSet<PathBuf>, workdir: &Path) -> (Vec<String>, Vec<String>, usize) {
    let mut near: Vec<_> = files.iter().collect();
    near.sort_by_key(|file| file.components().count());
    let mut length = 0;
    let names = near.into_iter().filter_map(|file| {
        let inside = file.strip_prefix(workdir).ok();
        let name = inside.unwrap_or(file);
        // For a name with a bracket codex would search the folder above, and that it cannot do here.
        is_told(name).then(|| (inside.is_some(), slashed(name)))
    });
    let fits = |(_, name): &(bool, String)| {
        length += name.len() + FRAME;
        length <= MAX_LENGTH
    };
    let told: Vec<_> = names.take(MAX_PLACES).take_while(fits).collect();
    let left = files.len() - told.len();
    let (here, elsewhere): (Vec<_>, Vec<_>) = told.into_iter().partition(|(is_here, _)| *is_here);
    let names = |told: Vec<(bool, String)>| told.into_iter().map(|(_, name)| name).collect();
    (names(here), names(elsewhere), left)
}

/// Without the `[a]` that `deny` writes into the name of something that is not there yet.
fn without_choices(name: &str) -> String {
    let mut plain = String::new();
    let mut rest = name;
    while let Some(letter) = rest.chars().next() {
        let one = rest.strip_prefix('[').and_then(|inside| {
            let letter = inside.chars().next()?;
            let after = inside[letter.len_utf8()..].strip_prefix(']')?;
            Some((letter, after))
        });
        let (letter, after) = one.unwrap_or((letter, &rest[letter.len_utf8()..]));
        plain.push(letter);
        rest = after;
    }
    plain
}

pub(super) fn is_pattern(name: &str) -> bool {
    name.contains(['*', '?', '['])
}

/// Whether codex takes this path as it is written.
fn is_told(path: &Path) -> bool {
    !is_pattern(&slashed(path))
}

/// The folder that codex searches for a pattern: all before the first letter that means something.
fn searched_for(pattern: &str) -> &str {
    let start = pattern.find(['*', '?', '[', '\\']).unwrap_or(pattern.len());
    pattern[..start]
        .rfind('/')
        .map_or("", |end| &pattern[..=end])
}

pub(super) fn real(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    real_path(path).unwrap_or_else(|_| path.to_owned())
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;

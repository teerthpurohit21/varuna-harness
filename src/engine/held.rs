//! Files that no snapshot has by itself, because git ignores them. One that is changed for a message goes
//! by name into the snapshots from before that, so that undo brings it back and the checks compare with
//! it. What stays out of them is known when the turn ends: a secret, a large file, and what a command
//! changed without a word.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::json;

use super::Engine;
use crate::Result;
use crate::permissions::checkpoint::MAX_UNTRACKED;
use crate::permissions::held::{self, Earlier};
use crate::verify::{Beside, Was};

/// What this turn has to do with files that no snapshot has. All paths are relative to the root.
#[derive(Default)]
pub(super) struct Unsaved {
    /// As they were when the turn began. Only in memory, because most are never needed.
    copies: HashMap<PathBuf, Earlier>,
    /// Those that are changed for this message without a copy, and how they are before that.
    lost: HashMap<PathBuf, Option<Mark>>,
    /// The same after the work for a message, as far as they were changed.
    said: BTreeSet<PathBuf>,
    /// All of this turn that undo cannot bring back.
    pub changed: BTreeSet<PathBuf>,
    /// The user knows that nobody can say which those are.
    is_told: bool,
}

/// Another one when somebody writes to the file.
type Mark = (u64, Option<SystemTime>);

fn mark(file: &Path) -> Option<Mark> {
    let found = file.symlink_metadata().ok()?;
    Some((found.len(), found.modified().ok()))
}

impl Unsaved {
    fn lost_now<'a>(&'a self, root: &'a Path) -> impl Iterator<Item = &'a PathBuf> {
        let lost = self.lost.iter();
        let changed = lost.filter(|(path, before)| mark(&root.join(path)) != **before);
        changed.map(|(path, _)| path)
    }

    /// What this turn is known to have changed although no snapshot shows it.
    pub fn known(&self, root: &Path) -> BTreeSet<PathBuf> {
        let all = self.said.iter().chain(self.lost_now(root));
        all.map(|path| root.join(path)).collect()
    }

    pub fn begin_turn(&mut self) {
        *self = Self {
            is_told: self.is_told,
            ..Self::default()
        };
    }
}

/// What the work for one message changed that no snapshot has.
pub(super) struct Uncovered {
    pub files: BTreeSet<PathBuf>,
    /// Those of them that were too large before for anybody to keep a copy.
    pub too_large: BTreeSet<PathBuf>,
    /// There can be others, and nobody could look for them.
    pub is_part: bool,
}

impl Engine {
    /// An agent is about to work. It says only afterwards which files it has changed.
    pub(super) async fn keep_copies(&mut self) {
        if self.unsaved.copies.is_empty() {
            let copies = self.before.copies(None).await;
            self.unsaved.copies = by_path(copies);
        }
    }

    /// One of our own tools is about to change this file.
    pub(super) async fn hold(&mut self, file: &Path) {
        let Ok(path) = file.strip_prefix(self.workspace.root()) else {
            return;
        };
        let path = path.to_owned();
        if !self.unsaved.copies.contains_key(&path) {
            let copy = self.before.copies(Some(&path)).await;
            self.unsaved.copies.extend(by_path(copy));
        }
        let before = mark(file);
        self.hold_all(&[(path, before)]).await;
    }

    /// The same for all that the agent says it has changed so far.
    pub(super) async fn hold_reported(&mut self) -> Result<()> {
        self.reports.catch_up(&mut self.session)?;
        let edited: BTreeSet<&String> = self.reports.edited.iter().collect();
        let edited = edited.into_iter().map(|file| self.workspace.place(file));
        let inside = edited.filter_map(|file| {
            let path = file.strip_prefix(self.workspace.root()).ok()?;
            Some((path.to_owned(), None))
        });
        let files: Vec<_> = inside.collect();
        self.hold_all(&files).await;
        Ok(())
    }

    async fn hold_all(&mut self, files: &[(PathBuf, Option<Mark>)]) {
        if files.is_empty() {
            return;
        }
        if let Err(error) = self.put_into_snapshots(files).await {
            // The work goes on, and undo names them.
            self.unsaved.lost.extend(files.iter().cloned());
            let names = files.iter().map(|(path, _)| path.display().to_string());
            let names = names.collect::<Vec<_>>().join(", ");
            self.live
                .notice(format!("No undo point for {names}: {error}"));
        }
    }

    async fn put_into_snapshots(&mut self, files: &[(PathBuf, Option<Mark>)]) -> Result<()> {
        // They differ when the user wrote something in the middle of the turn.
        let mut snapshots = vec![self.checkpoint.clone(), self.undo_from.clone()];
        snapshots.dedup();
        let mut known = Vec::new();
        for id in snapshots.into_iter().flatten() {
            known.push((self.known_of(&id, files).await?, id));
        }
        for (files, id) in known.into_iter().filter(|(files, _)| !files.is_empty()) {
            self.replace(&id, files).await?;
        }
        Ok(())
    }

    /// Those of the files that this snapshot lacks, as far as it is known how they were then.
    async fn known_of(
        &mut self,
        id: &str,
        files: &[(PathBuf, Option<Mark>)],
    ) -> Result<Vec<Earlier>> {
        let is_for_message = self.undo_from.as_deref() == Some(id);
        let paths: Vec<PathBuf> = files.iter().map(|(path, _)| path.clone()).collect();
        let left_out = held::left_out(&self.workspace, id, &paths).await?;
        let mut known = Vec::new();
        for (path, before) in files {
            let is_left_out = left_out.contains(path);
            let was = self.before.was(path, is_for_message).await;
            let earlier = match was {
                Was::There => self.unsaved.copies.get(path).cloned(),
                Was::Absent if is_left_out && held::is_open(self.workspace.root(), path) => {
                    Some(Earlier::absent(path.clone()))
                }
                _ => None,
            };
            let is_lost = earlier.is_none() && (is_left_out || was == Was::There);
            if is_lost && is_for_message {
                let lost = self.unsaved.lost.entry(path.clone());
                lost.or_insert(*before);
            }
            known.extend(earlier);
        }
        Ok(known)
    }

    /// Puts one that has these files as well in the place of this snapshot.
    async fn replace(&mut self, old: &str, files: Vec<Earlier>) -> Result<()> {
        let new = held::hold(&self.workspace, old, &files).await?;
        let paths: Vec<PathBuf> = files.into_iter().map(|file| file.path).collect();
        let is_for_message = self.undo_from.as_deref() == Some(old);
        let noted = self.before.held(old, &new, &paths, is_for_message).await;
        let event = json!({"id": new, "instead_of": old, "noted": noted});
        self.session.append("checkpoint", event)?;
        for snapshot in [&mut self.checkpoint, &mut self.undo_from] {
            if snapshot.as_deref() == Some(old) {
                *snapshot = Some(new.clone());
            }
        }
        Ok(())
    }

    /// Finds out what the work since `then` changed that no snapshot has. `is_saved` says whether the
    /// files after it are in one.
    pub(super) async fn uncovered_since(&mut self, then: &Beside, is_saved: bool) -> Uncovered {
        let seen = match self.ran_commands && is_saved {
            true => self.before.changed_beside(then).await,
            false => None,
        };
        // Our own tools say what they change.
        let is_part = self.ran_commands && seen.is_none();
        let lost = self.unsaved.lost_now(self.workspace.root()).cloned();
        let lost: Vec<PathBuf> = lost.collect();
        let marks = std::mem::take(&mut self.unsaved.lost);
        let was_large = |mark: &Option<Mark>| mark.is_some_and(|(size, _)| size > MAX_UNTRACKED);
        let large = marks.into_iter().filter(|(_, mark)| was_large(mark));
        let large: BTreeSet<PathBuf> = large.map(|(path, _)| path).collect();
        self.unsaved.said.extend(lost.iter().cloned());
        let mut files: BTreeSet<PathBuf> = seen.into_iter().flatten().collect();
        let named = files.clone();
        let is_named = |path: &PathBuf| path.ancestors().any(|path| named.contains(path));
        files.extend(lost.into_iter().filter(|path| !is_named(path)));
        self.unsaved.changed.extend(files.iter().cloned());
        if is_part && !self.helper && !std::mem::replace(&mut self.unsaved.is_told, true) {
            self.live.notice("Varuna cannot see here which files that git ignores are changed by commands and agents. Undo does not put those back.");
        }
        let mut too_large = self.before.too_large(&files, then).await;
        too_large.extend(large.intersection(&files).cloned());
        Uncovered {
            files,
            too_large,
            is_part,
        }
    }
}

fn by_path(copies: Vec<Earlier>) -> HashMap<PathBuf, Earlier> {
    let copies = copies.into_iter().map(|copy| (copy.path.clone(), copy));
    copies.collect()
}

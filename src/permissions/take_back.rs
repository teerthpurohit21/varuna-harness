//! Takes changes back file by file. A file that somebody else changed since keeps that change: `git`
//! and `checkpoint::restore` bring back whole states, and would throw it away.
//!
//! That each file goes back on its own, to how it was before the first change that is taken back, comes
//! from opencode (MIT, `licenses/opencode.txt`): `packages/core/src/session/revert.ts`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use super::checkpoint::{self, GITLINK, git, one};
use super::secrets::is_secret;
use crate::workspace::Workspace;
use crate::{Error, Result};

/// The files before and after something was done, as checkpoints.
#[derive(Debug, Clone)]
pub struct Change {
    pub before: String,
    /// `None` when nobody took one: then nothing shows which of the later changes belong to it.
    pub after: Option<String>,
}

/// Why a file was not put back, or not all the way.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Why {
    /// Somebody else changed it since.
    ChangedSince,
    /// Whoever changed it, since this checkpoint: the change has no end.
    CutOff(String),
    /// It is too large, unreadable, or in a repository of its own.
    NotSaved,
    /// Nobody has it from before, because git ignores it.
    NoCopy,
    /// These three say more than the two above.
    TooLarge,
    Secret,
    Repository,
}

#[derive(Debug, Default)]
pub struct TakenBack {
    /// Relative to the root.
    pub files: Vec<PathBuf>,
    pub left: Vec<(PathBuf, Why)>,
    /// All files right before and right after, when there was something to put back.
    pub around: Option<(String, String)>,
}

/// Mode and content of a file. `None` where there is none.
type State = Option<String>;

struct Edit {
    path: String,
    old: State,
    new: State,
}

/// Take these changes back, given from the first to the last. `only` limits it to some files.
pub async fn take_back(
    workspace: &Workspace,
    changes: &[Change],
    only: Option<&[PathBuf]>,
) -> Result<TakenBack> {
    let Some(first) = changes.first() else {
        return Ok(TakenBack::default());
    };
    let now = checkpoint::create(workspace, "before undo", "unknown").await?;
    let mut left: BTreeMap<String, Why> = BTreeMap::new();
    // Where each file goes: its state, and the change it had that state before.
    let mut goals: BTreeMap<String, (State, usize)> = BTreeMap::new();
    let held = &now.held.here;
    let mut next = now.id.clone();
    for (at, change) in changes.iter().enumerate().rev() {
        let until = change.after.as_ref().unwrap_or(&next);
        let (edits, mut unsaved) = edits(workspace, &change.before, until).await?;
        let [known_before, known_after] = [
            one(workspace, &change.before).await?.held.here,
            one(workspace, until).await?.held.here,
        ];
        for id in [&change.before, until, &now.id] {
            unsaved.extend(one(workspace, id).await?.skipped);
        }
        let since = states(workspace, until, &now.id).await?;
        for Edit { path, old, new } in edits {
            let meant = only.is_none_or(|only| only.iter().any(|file| *file == Path::new(&path)));
            if !meant || left.contains_key(&path) {
                continue;
            }
            // Only older checkpoints have it, and those do not say how it is now.
            if is_secret(Path::new(&path)) {
                left.insert(path, Why::NoCopy);
                continue;
            }
            // That git ignores it was found out later, so that it is not in one of the two says nothing.
            if held.contains(&path) && new.is_none() && !known_after.contains(&path) {
                continue;
            }
            if held.contains(&path) && old.is_none() && !known_before.contains(&path) {
                left.insert(path, Why::NoCopy);
                continue;
            }
            let is_unsaved = unsaved.iter().any(|l| Path::new(&path).starts_with(l));
            let is_now = match goals.get(&path) {
                Some((state, _)) => state,
                None => since.get(&path).unwrap_or(&new),
            };
            let why = match &change.after {
                _ if is_unsaved => Why::NotSaved,
                None => Why::CutOff(change.before.clone()),
                Some(_) if *is_now == new => {
                    goals.insert(path, (old, at));
                    continue;
                }
                // It is back already, by whoever did that.
                Some(_) if *is_now == old => continue,
                Some(_) => Why::ChangedSince,
            };
            left.insert(path, why);
        }
        next.clone_from(&change.before);
    }

    let mut groups: BTreeMap<usize, Vec<PathBuf>> = BTreeMap::new();
    for (path, (_, at)) in goals {
        groups
            .entry(at)
            .or_default()
            .push(workspace.root().join(path));
    }
    let mut files = BTreeSet::new();
    let mut touched = Vec::new();
    for (at, paths) in groups {
        let before = changes
            .get(at)
            .map_or(&first.before, |change| &change.before);
        touched.extend(paths.iter().cloned());
        match checkpoint::restore_only(workspace, before, &paths).await {
            Ok(changed) => {
                let root = workspace.root();
                let stays = paths.iter().filter_map(|path| path.strip_prefix(root).ok());
                let stays = stays.filter(|path| !changed.iter().any(|back| back == path));
                left.extend(stays.map(|path| (path.to_string_lossy().into_owned(), Why::NoCopy)));
                files.extend(changed);
            }
            Err(error) => {
                // Half of it would be neither how it was nor how it is wanted.
                return Err(
                    match checkpoint::restore_only(workspace, &now.id, &touched).await {
                        Ok(_) => error,
                        Err(worse) => Error::tool(format!(
                            "{error} And what was put back before that could not be undone: {worse} `varuna undo {}` brings all files back to how they were.",
                            short(&now.id)
                        )),
                    },
                );
            }
        }
    }
    let uncovered = checkpoint::uncovered(workspace, &first.before).await?;
    // Of a secret it is known by now whether one of the changes was to it.
    for path in uncovered.into_iter().filter(|path| !is_secret(path)) {
        left.entry(path.to_string_lossy().into_owned())
            .or_insert(Why::NotSaved);
    }
    let around = if files.is_empty() {
        None
    } else {
        let after = checkpoint::create(workspace, "after undo", "unknown").await?;
        Some((now.id, after.id))
    };
    Ok(TakenBack {
        files: files.into_iter().collect(),
        left: left
            .into_iter()
            .map(|(path, why)| (path.into(), why))
            .collect(),
        around,
    })
}

/// Enough of a checkpoint's id to name it.
pub fn short(id: &str) -> &str {
    id.get(..12).unwrap_or(id)
}

/// How the files that differ are in the second one.
async fn states(workspace: &Workspace, from: &str, to: &str) -> Result<HashMap<String, State>> {
    let (edits, _) = edits(workspace, from, to).await?;
    let states = edits.into_iter().map(|edit| (edit.path, edit.new));
    Ok(states.collect())
}

/// What differs between two checkpoints, and what in it could not be saved.
async fn edits(
    workspace: &Workspace,
    from: &str,
    to: &str,
) -> Result<(Vec<Edit>, BTreeSet<String>)> {
    if from == to {
        return Ok(Default::default());
    }
    let args = [
        "diff",
        "--raw",
        "-z",
        "--no-abbrev",
        "--no-renames",
        from,
        to,
        "--",
    ];
    let out = git(workspace, &args).await?;
    let mut fields = out.split(|b| *b == 0);
    let (mut edits, mut unsaved) = (Vec::new(), BTreeSet::new());
    while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
        let meta = String::from_utf8_lossy(meta);
        let mut parts = meta.trim_start_matches(':').split(' ');
        let mut part = || parts.next().unwrap_or_default().to_owned();
        let (modes, contents) = ([part(), part()], [part(), part()]);
        let nested = modes.iter().any(|mode| mode == GITLINK);
        let path = match String::from_utf8(path.to_vec()) {
            Ok(path) if !nested => path,
            Ok(path) => {
                unsaved.insert(path);
                continue;
            }
            Err(odd) => {
                unsaved.insert(String::from_utf8_lossy(odd.as_bytes()).into_owned());
                continue;
            }
        };
        let [old, new] = [0, 1].map(|at| {
            let there = modes[at].bytes().any(|b| b != b'0');
            there.then(|| format!("{} {}", modes[at], contents[at]))
        });
        edits.push(Edit { path, old, new });
    }
    Ok((edits, unsaved))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::super::checkpoint::tests::with_secrets;
    use super::*;

    struct Folder {
        dir: tempfile::TempDir,
        workspace: Workspace,
    }

    impl Folder {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let workspace = Workspace::at(dir.path()).unwrap();
            Self { dir, workspace }
        }

        fn put(&self, path: &str, content: &str) {
            let path = self.dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }

        fn get(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.dir.path().join(path)).ok()
        }

        async fn point(&self) -> String {
            let point = checkpoint::create(&self.workspace, "now", "unknown");
            point.await.unwrap().id
        }

        /// One change, by an agent.
        async fn change(&self, files: &[(&str, &str)]) -> Change {
            let before = self.point().await;
            files.iter().for_each(|(path, text)| self.put(path, text));
            let after = Some(self.point().await);
            Change { before, after }
        }

        async fn back(&self, changes: &[Change]) -> TakenBack {
            take_back(&self.workspace, changes, None).await.unwrap()
        }
    }

    fn left(taken: &TakenBack) -> Vec<(&str, &Why)> {
        let left = taken.left.iter();
        left.map(|(path, why)| (path.to_str().unwrap(), why))
            .collect()
    }

    #[tokio::test]
    async fn each_file_goes_back_to_before_the_first_change_to_it() {
        let folder = Folder::new();
        folder.put("a", "a0");
        let one = folder.change(&[("a", "a1"), ("new/deep", "x")]).await;
        folder.put("mine", "between the two");
        let two = folder.change(&[("a", "a2"), ("b", "b2")]).await;

        let taken = folder.back(&[one, two]).await;
        assert_eq!(folder.get("a").unwrap(), "a0");
        assert_eq!(folder.get("mine").unwrap(), "between the two");
        assert!(folder.get("b").is_none() && !folder.dir.path().join("new").exists());
        assert_eq!(taken.files.len(), 3, "{taken:?}");
        assert!(taken.left.is_empty(), "{taken:?}");

        // And the other way round.
        let (before, after) = taken.around.unwrap();
        let undone = [Change {
            before,
            after: Some(after),
        }];
        let again = take_back(&folder.workspace, &undone, Some(&taken.files));
        assert_eq!(again.await.unwrap().files.len(), 3);
        assert_eq!(folder.get("a").unwrap(), "a2");
        assert_eq!(folder.get("new/deep").unwrap(), "x");
    }

    #[tokio::test]
    async fn a_later_edit_by_somebody_else_stays_and_is_named() {
        let folder = Folder::new();
        folder.put("a", "a0");
        folder.put("b", "b0");
        let one = folder.change(&[("a", "a1"), ("b", "b1")]).await;
        folder.put("a", "mine");
        let taken = folder.back(&[one]).await;
        assert_eq!(folder.get("a").unwrap(), "mine");
        assert_eq!(folder.get("b").unwrap(), "b0");
        assert_eq!(left(&taken), [("a", &Why::ChangedSince)]);
    }

    #[tokio::test]
    async fn an_edit_between_two_changes_stays_and_only_the_later_change_goes() {
        let folder = Folder::new();
        folder.put("a", "a0");
        let one = folder.change(&[("a", "a1")]).await;
        folder.put("a", "a1 and mine");
        let two = folder.change(&[("a", "a2")]).await;
        let taken = folder.back(&[one, two]).await;
        assert_eq!(folder.get("a").unwrap(), "a1 and mine");
        assert_eq!(left(&taken), [("a", &Why::ChangedSince)]);
    }

    #[tokio::test]
    async fn a_file_that_is_back_already_is_no_reason_to_worry() {
        let folder = Folder::new();
        folder.put("a", "a0");
        let one = folder.change(&[("a", "a1")]).await;
        folder.put("a", "a0");
        let taken = folder.back(&[one]).await;
        assert!(taken.left.is_empty() && taken.files.is_empty());
        assert!(taken.around.is_none());
    }

    #[tokio::test]
    async fn work_that_was_cut_off_is_left_because_nobody_knows_whose_it_is() {
        let folder = Folder::new();
        folder.put("a", "a0");
        folder.put("c", "c0");
        let whole = folder.change(&[("a", "a1"), ("c", "c1")]).await;
        let cut = Change {
            before: folder.point().await,
            after: None,
        };
        folder.put("a", "whose?");
        let last = folder.change(&[("b", "b1")]).await;

        let why = Why::CutOff(cut.before.clone());
        let taken = folder.back(&[whole, cut, last]).await;
        assert_eq!(folder.get("a").unwrap(), "whose?");
        assert_eq!(folder.get("c").unwrap(), "c0");
        assert!(folder.get("b").is_none());
        assert_eq!(left(&taken), [("a", &why)]);
    }

    #[tokio::test]
    async fn what_could_not_be_saved_is_named_and_not_touched() {
        let folder = Folder::new();
        folder.put("a", "a0");
        folder.put("big", "small so far");
        let large = "x".repeat(3 << 20);
        let one = folder.change(&[("a", "a1"), ("big", &large)]).await;
        let taken = folder.back(&[one]).await;
        assert_eq!(folder.get("a").unwrap(), "a0");
        assert_eq!(folder.get("big").unwrap().len(), large.len());
        assert_eq!(left(&taken), [("big", &Why::NotSaved)]);
    }

    #[tokio::test]
    async fn a_secret_that_older_checkpoints_have_stays_and_is_named_when_it_was_changed() {
        let folder = Folder::new();
        let point = async || {
            let point = with_secrets(&folder.workspace, "old", &[".ENV", "Same.PEM"]);
            point.await.id
        };
        folder.put("a", "a0");
        folder.put(".ENV", "KEY=0");
        folder.put("Same.PEM", "KEY=0");
        let before = point().await;
        folder.put("a", "a1");
        folder.put(".ENV", "KEY=1");
        let after = Some(point().await);
        let taken = folder.back(&[Change { before, after }]).await;
        assert_eq!(folder.get("a").unwrap(), "a0");
        assert_eq!(folder.get(".ENV").unwrap(), "KEY=1");
        assert_eq!(left(&taken), [(".ENV", &Why::NoCopy)]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn when_one_file_cannot_be_put_back_none_is() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Folder::new();
        folder.put("a", "a0");
        folder.put("shut/b", "b0");
        let one = folder.change(&[("a", "a1")]).await;
        let two = folder.change(&[("shut/b", "b1")]).await;
        let shut = folder.dir.path().join("shut");
        let set = |mode| fs::set_permissions(&shut, fs::Permissions::from_mode(mode)).unwrap();
        set(0o500);
        let done = take_back(&folder.workspace, &[one, two], None).await;
        set(0o700);
        assert!(done.is_err());
        assert_eq!(folder.get("a").unwrap(), "a1");
        assert_eq!(folder.get("shut/b").unwrap(), "b1");
    }
}

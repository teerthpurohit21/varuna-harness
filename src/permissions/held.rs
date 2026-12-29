//! Files that git ignores, in checkpoints all the same: those that a chat changes itself go in by name.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::checkpoint::{
    MAX_UNTRACKED, check_settings, commit, git, ignored, lock, one, run_with, secrets, shadow,
    verify_id,
};
use super::secrets::is_secret;
use crate::workspace::{Workspace, slashed};
use crate::{Error, Result};

/// Files that are in checkpoints although git ignores them, because `hold` named them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Held {
    /// This checkpoint is about these: one that is not in it was not there.
    pub here: BTreeSet<String>,
    /// These are in other checkpoints, and this one says nothing of them.
    pub elsewhere: BTreeSet<String>,
    /// The checkpoint that this one is a fuller version of.
    pub instead_of: Option<String>,
}

impl Held {
    pub fn of(files: BTreeSet<String>) -> Self {
        Self {
            here: files,
            ..Self::default()
        }
    }

    pub fn all(self) -> BTreeSet<String> {
        self.here.into_iter().chain(self.elsewhere).collect()
    }
}

/// How a file was that git ignores.
#[derive(Debug, Clone)]
pub struct Earlier {
    /// Relative to the root.
    pub path: PathBuf,
    /// `None` where there was none.
    pub content: Option<Vec<u8>>,
    pub is_program: bool,
}

impl Earlier {
    pub fn absent(path: PathBuf) -> Self {
        Self {
            path,
            content: None,
            is_program: false,
        }
    }

    /// As it is now. `None` for what no snapshot may have: what holds secrets, is too large or no file.
    pub fn read(root: &Path, path: PathBuf) -> Option<Self> {
        let full = root.join(&path);
        if !can_be_held(root, &path) {
            return None;
        }
        #[cfg(unix)]
        let is_program = {
            use std::os::unix::fs::PermissionsExt;
            full.metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o100 != 0)
        };
        #[cfg(not(unix))]
        let is_program = false;
        // Without its content it is as good as one that cannot be held.
        let content = Some(std::fs::read(full).ok()?);
        Some(Self {
            path,
            content,
            is_program,
        })
    }
}

/// A file of its own, not too large, and in a place that is open to checkpoints.
pub(super) fn can_be_held(root: &Path, path: &Path) -> bool {
    let is_file = |m: std::fs::Metadata| m.is_file() && m.len() <= MAX_UNTRACKED;
    is_open(root, path) && root.join(path).symlink_metadata().is_ok_and(is_file)
}

/// Whether a file with this name, relative to the root, may be in a checkpoint: it holds no secrets by
/// its name, and git takes nothing that is behind a link or in a repository of its own.
pub fn is_open(root: &Path, path: &Path) -> bool {
    let mut folders = path.ancestors().skip(1).filter(|f| *f != Path::new(""));
    let is_other = |folder: &Path| {
        let folder = root.join(folder);
        folder.is_symlink() || folder.join(".git").symlink_metadata().is_ok()
    };
    !is_secret(path) && !folders.any(is_other)
}

/// The same checkpoint with these files as they were then, for a file that turns out to matter although
/// git ignores it. All later ones have them too. Returns its id, which stands for the old one.
pub async fn hold(workspace: &Workspace, id: &str, files: &[Earlier]) -> Result<String> {
    verify_id(workspace, id).await?;
    let _guard = lock(workspace).await?;
    let mut point = one(workspace, id).await?;
    let mut others = one(workspace, "HEAD").await?.held.all();
    let mut held = std::mem::take(&mut point.held.here);
    // The usual index knows which files are as they were, and stays as it is.
    let own = tempfile::tempdir()?;
    let index = own.path().join("index");
    let (dir, root) = (shadow(workspace), workspace.root());
    check_settings(&dir)?;
    let ask = async |args: &[&str], input: Option<&[u8]>| {
        let done = run_with(&index, &dir, root, args, input).await?;
        match done.code {
            Some(0) => Ok(String::from_utf8_lossy(&done.stdout).trim().to_owned()),
            _ => Err(Error::tool("The checkpoint could not take the file.")),
        }
    };
    ask(&["read-tree", id], None).await?;
    let mut list = Vec::new();
    // An older one can have some. This is how git is told to drop a file.
    let names = git(workspace, &["ls-tree", "-r", "--name-only", "-z", id]).await?;
    let nothing = "0".repeat(point.id.len());
    for name in secrets(&names) {
        list.extend([format!("0 {nothing}\t").as_bytes(), name, b"\0"].concat());
    }
    for file in files.iter().filter(|file| !is_secret(&file.path)) {
        let path = slashed(&file.path);
        if let Some(content) = &file.content {
            let blob = ask(&["hash-object", "-w", "--stdin"], Some(content)).await?;
            let mode = if file.is_program { "100755" } else { "100644" };
            list.extend(format!("{mode} {blob}\t{path}\0").into_bytes());
        }
        held.insert(path);
    }
    ask(&["update-index", "-z", "--index-info"], Some(&list)).await?;
    let tree = ask(&["write-tree"], None).await?;
    others.retain(|path| !held.contains(path));
    point.held = Held {
        here: held,
        elsewhere: others,
        instead_of: Some(point.id.clone()),
    };
    Ok(commit(workspace, &tree, &point).await?.id)
}

/// Those of these files, relative to the root, that this checkpoint says nothing of: git ignores them, or
/// they have no place in one.
pub async fn left_out(workspace: &Workspace, id: &str, files: &[PathBuf]) -> Result<Vec<PathBuf>> {
    verify_id(workspace, id).await?;
    let mut paths: Vec<String> = files.iter().map(|file| slashed(file)).collect();
    let held = one(workspace, id).await?.held.here;
    paths.retain(|path| !held.contains(path));
    // Git gives no answer about these, and none has them.
    let root = workspace.root();
    let (paths, closed): (Vec<String>, Vec<String>) = paths
        .into_iter()
        .partition(|path| is_open(root, Path::new(path)));
    let mut left_out: Vec<PathBuf> = closed.into_iter().map(PathBuf::from).collect();
    if paths.is_empty() {
        return Ok(left_out);
    }
    let mut args = vec![
        "--literal-pathspecs",
        "ls-tree",
        "-r",
        "--name-only",
        "-z",
        id,
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    let tree = git(workspace, &args).await?;
    let there: HashSet<&[u8]> = tree.split(|byte| *byte == 0).collect();
    let rest: Vec<&String> = paths
        .iter()
        .filter(|p| !there.contains(p.as_bytes()))
        .collect();
    let ignored = ignored(workspace, &rest).await?;
    left_out.extend(ignored.into_iter().map(PathBuf::from));
    left_out.sort();
    Ok(left_out)
}

/// Files that git ignores and that are there, of which this checkpoint says nothing although others do.
pub async fn elsewhere(workspace: &Workspace, id: &str) -> Result<Vec<PathBuf>> {
    let mut held = one(workspace, "HEAD").await?.held.all();
    let here = one(workspace, id).await?.held.here;
    held.retain(|path| !here.contains(path));
    let paths: Vec<PathBuf> = held.into_iter().map(PathBuf::from).collect();
    let there = |path: &PathBuf| workspace.root().join(path).symlink_metadata().is_ok();
    left_out(
        workspace,
        id,
        &paths.into_iter().filter(there).collect::<Vec<_>>(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::super::checkpoint::tests::with_secrets;
    use super::super::checkpoint::{create, list, restore, restore_only};
    use super::*;

    struct Folder {
        _dir: tempfile::TempDir,
        ws: Workspace,
    }

    impl Folder {
        /// Git ignores `*.local` in it.
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let ws = Workspace::at(dir.path()).unwrap();
            let folder = Self { _dir: dir, ws };
            folder.put(".gitignore", "*.local\n");
            folder
        }

        fn put(&self, path: &str, content: &str) {
            let path = self.ws.root().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }

        fn get(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.ws.root().join(path)).ok()
        }

        async fn point(&self) -> String {
            create(&self.ws, "now", "unknown").await.unwrap().id
        }

        async fn hold(&self, id: &str, files: &[Earlier]) -> String {
            hold(&self.ws, id, files).await.unwrap()
        }

        fn now(&self, path: &str) -> Earlier {
            Earlier::read(self.ws.root(), path.into()).unwrap()
        }

        async fn tree(&self, id: &str) -> String {
            let args = ["ls-tree", "-r", "--name-only", id];
            String::from_utf8(git(&self.ws, &args).await.unwrap()).unwrap()
        }
    }

    #[tokio::test]
    async fn a_held_file_goes_back_and_one_that_was_not_there_goes_away() {
        let folder = Folder::new();
        folder.put("a.local", "a1");
        let old = folder.point().await;
        let files = [folder.now("a.local"), Earlier::absent("b.local".into())];
        let id = folder.hold(&old, &files).await;
        folder.put("a.local", "a2");
        folder.put("b.local", "b2");
        let tree = folder.tree(&folder.point().await).await;
        assert!(tree.contains("a.local") && tree.contains("b.local"));
        assert_eq!(restore(&folder.ws, &id).await.unwrap().len(), 2);
        assert_eq!(folder.get("a.local").unwrap(), "a1");
        assert!(folder.get("b.local").is_none());
        // The user is shown the fuller one alone.
        let all = list(&folder.ws).await.unwrap();
        assert!(all.iter().any(|point| point.id == id) && all.iter().all(|p| p.id != old));
    }

    #[tokio::test]
    async fn a_checkpoint_that_says_nothing_of_a_file_leaves_it_and_names_it() {
        let folder = Folder::new();
        folder.put("a", "1");
        let first = folder.point().await;
        folder.put("a", "2");
        folder.put("a.local", "mine");
        let second = folder.point().await;
        let second = folder.hold(&second, &[folder.now("a.local")]).await;
        // One that is made fuller later knows of its own files alone.
        let first = folder
            .hold(&first, &[Earlier::absent("b.local".into())])
            .await;
        folder.put("a.local", "its");
        for id in [&first, &second] {
            restore(&folder.ws, id).await.unwrap();
        }
        assert_eq!(folder.get("a.local").unwrap(), "mine");
        restore(&folder.ws, &first).await.unwrap();
        assert_eq!(folder.get("a.local").unwrap(), "mine");
        assert_eq!(
            elsewhere(&folder.ws, &first).await.unwrap(),
            [PathBuf::from("a.local")]
        );
        assert!(elsewhere(&folder.ws, &second).await.unwrap().is_empty());
        let only = [folder.ws.root().join("a.local")];
        let back = restore_only(&folder.ws, &first, &only).await.unwrap();
        assert!(back.is_empty() && folder.get("a.local").is_some());
    }

    #[tokio::test]
    async fn no_secret_link_or_large_file_is_ever_held() {
        let folder = Folder::new();
        let root = folder.ws.root();
        folder.put(".env", "KEY=1");
        folder.put("a.local", "a");
        let id = folder.point().await;
        assert!(Earlier::read(root, ".env".into()).is_none());
        let mut secret = folder.now("a.local");
        secret.path = ".env".into();
        let id = folder.hold(&id, &[secret, folder.now("a.local")]).await;
        assert_eq!(folder.tree(&id).await, ".gitignore\na.local\n");

        let large = fs::File::create(root.join("a.local")).unwrap();
        large.set_len(MAX_UNTRACKED + 1).unwrap();
        assert!(Earlier::read(root, "a.local".into()).is_none());
        let now = create(&folder.ws, "now", "unknown").await.unwrap();
        assert_eq!(now.skipped, ["a.local"]);
        assert_eq!(folder.tree(&now.id).await, ".gitignore\n");

        #[cfg(unix)]
        {
            folder.put("real/b.local", "b");
            std::os::unix::fs::symlink("real", root.join("link")).unwrap();
            assert!(Earlier::read(root, "link/b.local".into()).is_none());
        }
    }

    #[tokio::test]
    async fn a_fuller_version_of_an_older_checkpoint_has_no_secret_of_it() {
        let folder = Folder::new();
        folder.put("a.local", "a");
        folder.put(".ENV", "KEY=1");
        let old = with_secrets(&folder.ws, "old", &[".ENV"]).await;
        assert_eq!(folder.tree(&old.id).await, ".ENV\n.gitignore\n");
        let id = folder.hold(&old.id, &[folder.now("a.local")]).await;
        assert_eq!(folder.tree(&id).await, ".gitignore\na.local\n");
    }

    #[tokio::test]
    async fn what_is_left_out_is_ignored_and_not_in_the_checkpoint_already() {
        let folder = Folder::new();
        folder.put("a", "1");
        folder.put("a.local", "1");
        folder.put("b.local", "1");
        let id = folder.point().await;
        let id = folder.hold(&id, &[folder.now("a.local")]).await;
        let files = ["a", "new", "a.local", "b.local", ".env"].map(PathBuf::from);
        let left = left_out(&folder.ws, &id, &files).await.unwrap();
        assert_eq!(left, [".env", "b.local"].map(PathBuf::from));
        // A repository of its own keeps its files itself.
        folder.put("nested/.git/HEAD", "x");
        folder.put("nested/a", "1");
        assert!(Earlier::read(folder.ws.root(), "nested/a".into()).is_none());
        let nested = [PathBuf::from("nested/a")];
        let left = left_out(&folder.ws, &id, &nested).await.unwrap();
        assert_eq!(left, nested);
        assert!(left_out(&folder.ws, "main", &files).await.is_err());
    }
}

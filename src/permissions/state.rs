//! The files as they were at some point, laid out beside the present ones.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::checkpoint::{ATTRIBUTES, GITLINK, git, one, run, run_in, shadow};
use super::held;
use super::secrets::is_secret;
use crate::vcs;
use crate::workspace::{Workspace, real_path, slashed};
use crate::{Error, Result};

/// Where the project is in the repository that it belongs to. Its files can lead to others in there,
/// such as `../tsconfig.base.json`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Place {
    pub top: PathBuf,
    /// Empty when the project is the whole repository, or belongs to none.
    pub inside: PathBuf,
}

impl Place {
    pub(crate) async fn of(workspace: &Workspace) -> Self {
        let root = workspace.root();
        let ask = async |args: &[&str]| vcs::git::run(root, args).await.ok();
        // Somebody can keep a repository of settings around all their projects. Those stand alone,
        // as does a folder that git knows nothing of.
        let is_part = ask(&["rev-parse", "--verify", "--quiet", "HEAD:./"]).await;
        let top = match is_part {
            Some(_) => ask(&["rev-parse", "--show-toplevel"]).await,
            None => None,
        };
        let place = top.and_then(|top| {
            let top = real_path(top).ok()?;
            let inside = root.strip_prefix(&top).ok()?.to_path_buf();
            Some(Self { top, inside })
        });
        place.unwrap_or_else(|| Self {
            top: root.to_path_buf(),
            inside: PathBuf::new(),
        })
    }

    /// What is around the project on the way up to the top.
    fn around(&self) -> std::io::Result<Vec<String>> {
        let mut found = Vec::new();
        for path in self
            .inside
            .ancestors()
            .filter(|path| *path != Path::new(""))
        {
            let above = path.parent().unwrap_or(Path::new(""));
            for entry in self.top.join(above).read_dir()? {
                let entry = above.join(entry?.file_name());
                if entry != path && !entry.ends_with(".git") {
                    found.push(slashed(&entry));
                }
            }
        }
        Ok(found)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum State {
    Checkpoint(String),
    /// Of the user's own repository.
    Commit(String),
}

impl State {
    fn id(&self) -> &str {
        match self {
            Self::Checkpoint(id) | Self::Commit(id) => id,
        }
    }

    async fn ask(&self, workspace: &Workspace, args: &[&str]) -> Result<Vec<u8>> {
        match self {
            Self::Checkpoint(_) => git(workspace, args).await,
            Self::Commit(_) => {
                let said = vcs::git::run(workspace.root(), args).await?;
                Ok(said.into_bytes())
            }
        }
    }

    async fn objects(&self, workspace: &Workspace) -> Result<PathBuf> {
        match self {
            Self::Checkpoint(_) => Ok(shadow(workspace).join("objects")),
            Self::Commit(_) => {
                let args = ["rev-parse", "--git-path", "objects"];
                let path = vcs::git::run(workspace.root(), &args).await?;
                Ok(workspace.root().join(path.trim_end()))
            }
        }
    }

    /// Whether it holds the whole repository, and not only the project.
    pub(crate) fn is_of_repository(&self) -> bool {
        matches!(self, Self::Commit(_))
    }

    /// Puts the files into `folder`, which is empty and stands for the top of the repository. It
    /// becomes one of its own. The user's is only read.
    pub(crate) async fn lay_out(
        &self,
        workspace: &Workspace,
        place: &Place,
        folder: &Path,
    ) -> Result<()> {
        borrowing(folder, &self.objects(workspace).await?).await?;
        let own = async |args: &[&str]| in_own(folder, args).await;
        if self.is_of_repository() || place.inside == Path::new("") {
            own(&["read-tree", "--reset", "-u", self.id()]).await?;
            return own(&["update-ref", "HEAD", self.id()]).await;
        }
        let inside = format!("--prefix={}/", slashed(&place.inside));
        own(&["read-tree", &inside, "-u", self.id()]).await
    }

    /// The names of the files of the project in it, with `/`.
    pub(crate) async fn files(&self, workspace: &Workspace) -> Result<HashSet<String>> {
        let args = ["ls-tree", "-r", "--name-only", "-z", self.id()];
        Ok(names(&self.ask(workspace, &args).await?).collect())
    }

    /// What these files of the project held. Those that it does not have are left out.
    pub(crate) async fn texts(
        &self,
        workspace: &Workspace,
        place: &Place,
        files: &[&str],
    ) -> Result<HashMap<String, String>> {
        let inside = match self {
            Self::Checkpoint(_) => Path::new(""),
            Self::Commit(_) => &place.inside,
        };
        // Git takes one name on each line.
        let files = files.iter().filter(|file| !file.contains('\n'));
        let files: Vec<&str> = files.copied().collect();
        let name = |file: &&str| format!("{}:{}\n", self.id(), slashed(&inside.join(file)));
        let asked: String = files.iter().map(name).collect();
        let args = ["cat-file", "--batch"];
        let asked = Some(asked.as_bytes());
        let said = match self {
            Self::Checkpoint(_) => run(workspace, &args, asked).await?,
            Self::Commit(_) => {
                let dir = ["rev-parse", "--absolute-git-dir"];
                let dir = vcs::git::run(workspace.root(), &dir).await?;
                run_in(Path::new(dir.trim_end()), workspace.root(), &args, asked).await?
            }
        };
        Ok(texts(&files, &said.stdout))
    }

    /// Of all its files together, in bytes.
    pub(crate) async fn size(&self, workspace: &Workspace) -> Result<u64> {
        // The whole tree, also when the project is only a part of it.
        let args = ["ls-tree", "-r", "-l", "-z", "--full-tree", self.id()];
        let tree = self.ask(workspace, &args).await?;
        let sizes = names(&tree).filter_map(|entry| {
            let (about, _) = entry.split_once('\t')?;
            // A repository inside has none.
            about.split_whitespace().last()?.parse::<u64>().ok()
        });
        Ok(sizes.sum())
    }

    /// What is there now and never in such a state: ignored or secret files, those that are too large,
    /// repositories inside, and what is around the project. A folder stands for all in it. The names
    /// begin at the top of the repository.
    pub(crate) async fn left_out(
        &self,
        workspace: &Workspace,
        place: &Place,
    ) -> Result<Vec<String>> {
        if self.is_of_repository() {
            return self.missing(&Workspace::at(&place.top)?).await;
        }
        let missing = self.missing(workspace).await?;
        let missing = missing.iter().map(|path| slashed(&place.inside.join(path)));
        Ok(missing.chain(place.around()?).collect())
    }

    async fn missing(&self, workspace: &Workspace) -> Result<Vec<String>> {
        let args = [
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ];
        let mut paths: Vec<String> = names(&self.ask(workspace, &args).await?).collect();
        if let Self::Checkpoint(id) = self {
            paths.extend(one(workspace, id).await?.skipped);
            // Git does not name them, because they are in later ones.
            let held = held::elsewhere(workspace, id).await?;
            paths.extend(held.iter().map(|path| slashed(path)));
        }
        let tree = self
            .ask(workspace, &["ls-tree", "-r", "-z", self.id()])
            .await?;
        let inside = names(&tree).filter_map(|entry| {
            let path = entry.strip_prefix(GITLINK)?.split_once('\t')?.1;
            Some(path.to_owned())
        });
        paths.extend(inside);
        if let Self::Checkpoint(_) = self {
            let args = ["ls-files", "-z", "--others", "--exclude-standard"];
            let others = self.ask(workspace, &args).await?;
            // An older one can have a secret all the same.
            let is_saved = |path: &str| {
                names(&tree).any(|entry| entry.split_once('\t').is_some_and(|(_, one)| one == path))
            };
            let secret = names(&others).filter(|path| is_secret(Path::new(path)));
            paths.extend(secret.filter(|path| !is_saved(path)));
        }
        Ok(paths)
    }
}

async fn in_own(folder: &Path, args: &[&str]) -> Result<()> {
    let done = run_in(&folder.join(".git"), folder, args, None).await?;
    match done.code {
        Some(0) => Ok(()),
        _ => Err(Error::tool(format!("git {} failed", args.join(" ")))),
    }
}

/// Makes `folder` a repository that has all that is in `objects`, without copying it.
pub(super) async fn borrowing(folder: &Path, objects: &Path) -> Result<()> {
    in_own(folder, &["init", "-q", "--template="]).await?;
    let dir = folder.join(".git");
    std::fs::create_dir_all(dir.join("info"))?;
    std::fs::create_dir_all(dir.join("objects/info"))?;
    std::fs::write(dir.join("info/attributes"), ATTRIBUTES)?;
    let objects = format!("{}\n", objects.display());
    Ok(std::fs::write(
        dir.join("objects/info/alternates"),
        objects,
    )?)
}

/// Takes the answers of `git cat-file --batch` apart, one for each of `files`.
fn texts(files: &[&str], mut said: &[u8]) -> HashMap<String, String> {
    let mut texts = HashMap::new();
    for file in files {
        let Some(end) = said.iter().position(|byte| *byte == b'\n') else {
            break;
        };
        let (head, rest) = said.split_at(end + 1);
        said = rest;
        let head = String::from_utf8_lossy(head);
        // `<id> blob <size>`, or `<name> missing` with nothing after it.
        let mut words = head.split_whitespace().rev();
        let size = words.next().and_then(|size| size.parse::<usize>().ok());
        let Some((size, kind)) = size.zip(words.next()) else {
            continue;
        };
        let Some((text, rest)) = said.split_at_checked(size) else {
            break;
        };
        said = rest.get(1..).unwrap_or_default();
        if kind == "blob" {
            texts.insert(
                (*file).to_owned(),
                String::from_utf8_lossy(text).into_owned(),
            );
        }
    }
    texts
}

/// shortcut: a name that is not UTF-8 is left out, until somebody has one.
fn names(list: &[u8]) -> impl Iterator<Item = String> {
    list.split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .filter_map(|name| String::from_utf8(name.to_vec()).ok())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::permissions::checkpoint;

    fn put(root: &Path, path: &str, content: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[tokio::test]
    async fn an_earlier_state_stands_beside_the_present_one() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path()).unwrap();
        put(dir.path(), ".gitignore", "out/\n");
        put(dir.path(), "src/a.py", "old\r\n");
        put(dir.path(), "out/b.js", "built");
        put(dir.path(), ".env", "KEY=1");
        put(dir.path(), "Server.PEM", "KEY=1");
        let point = checkpoint::create(&workspace, "before", "unknown")
            .await
            .unwrap();
        put(dir.path(), "src/a.py", "new");
        put(dir.path(), "src/later.py", "later");

        let state = State::Checkpoint(point.id);
        let copy = tempfile::tempdir().unwrap();
        let place = Place::of(&workspace).await;
        assert_eq!(place.top, workspace.root());
        state
            .lay_out(&workspace, &place, copy.path())
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(copy.path().join("src/a.py")).unwrap(),
            "old\r\n"
        );
        for absent in ["src/later.py", "out", ".env", "Server.PEM"] {
            assert!(!copy.path().join(absent).exists(), "{absent}");
        }
        assert_eq!(
            fs::read_to_string(dir.path().join("src/a.py")).unwrap(),
            "new"
        );

        let files = state.files(&workspace).await.unwrap();
        assert!(files.contains("src/a.py") && !files.contains("src/later.py"));
        let asked = ["src/later.py", "src", "src/a.py", ".gitignore"];
        let texts = state.texts(&workspace, &place, &asked).await.unwrap();
        assert_eq!(texts.len(), 2, "{texts:?}");
        assert_eq!(
            (&*texts["src/a.py"], &*texts[".gitignore"]),
            ("old\r\n", "out/\n")
        );
        let mut left_out = state.left_out(&workspace, &place).await.unwrap();
        left_out.sort();
        assert_eq!(left_out, [".env", ".varuna/", "Server.PEM", "out/"]);
    }

    #[tokio::test]
    async fn a_commit_of_the_user_is_only_read() {
        let dir = vcs::git::tests::repo().await;
        let first = vcs::git::tests::commit(dir.path(), "a.py", "old").await;
        put(dir.path(), "a.py", "new");
        let workspace = Workspace::at(dir.path()).unwrap();
        let status = async || {
            let args = ["status", "--porcelain", "--branch"];
            vcs::git::run(dir.path(), &args).await.unwrap()
        };
        let before = status().await;
        let copy = tempfile::tempdir().unwrap();
        let state = State::Commit(first);
        let place = Place::of(&workspace).await;
        state
            .lay_out(&workspace, &place, copy.path())
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(copy.path().join("a.py")).unwrap(), "old");
        assert_eq!(status().await, before);
    }

    #[tokio::test]
    async fn a_project_that_is_a_folder_of_a_repository_keeps_its_place() {
        let dir = vcs::git::tests::repo().await;
        put(dir.path(), "apps/web/a.js", "old");
        put(dir.path(), "apps/api/b.js", "beside");
        put(dir.path(), "base.json", "{}");
        for args in [&["add", "-A"][..], &["commit", "-qm", "all"]] {
            vcs::git::run(dir.path(), args).await.unwrap();
        }
        let id = vcs::git::run(dir.path(), &["rev-parse", "HEAD"])
            .await
            .unwrap();
        put(dir.path(), "apps/api/b.js", "changed beside");
        let workspace = Workspace::at(dir.path().join("apps/web")).unwrap();
        let point = checkpoint::create(&workspace, "before", "unknown")
            .await
            .unwrap();
        put(dir.path(), "apps/web/a.js", "new");
        let place = Place::of(&workspace).await;
        assert_eq!(place.inside, Path::new("apps/web"));

        for (state, beside) in [
            (State::Commit(id), Some("beside")),
            (State::Checkpoint(point.id), None),
        ] {
            let copy = tempfile::tempdir().unwrap();
            state
                .lay_out(&workspace, &place, copy.path())
                .await
                .unwrap();
            let read = |path| fs::read_to_string(copy.path().join(path)).ok();
            assert_eq!(read("apps/web/a.js").as_deref(), Some("old"));
            assert_eq!(read("apps/api/b.js").as_deref(), beside);
            let files = state.files(&workspace).await.unwrap();
            assert_eq!(files.into_iter().collect::<Vec<_>>(), ["a.js"]);
            let texts = state.texts(&workspace, &place, &["a.js"]).await.unwrap();
            assert_eq!(texts["a.js"], "old");
            let left_out = state.left_out(&workspace, &place).await.unwrap();
            let around = |name: &str| left_out.iter().any(|path| path == name);
            assert_eq!(around("apps/api"), beside.is_none(), "{left_out:?}");
            assert_eq!(around("base.json"), beside.is_none(), "{left_out:?}");
        }
    }

    #[tokio::test]
    async fn a_repository_that_does_not_hold_the_project_is_not_its_place() {
        let dir = vcs::git::tests::repo().await;
        vcs::git::tests::commit(dir.path(), ".settings", "x").await;
        put(dir.path(), "code/a.py", "x");
        let workspace = Workspace::at(dir.path().join("code")).unwrap();
        assert_eq!(Place::of(&workspace).await.top, workspace.root());
    }
}

//! Whether what git finds for a folder belongs to it. In a folder that somebody packed or copied, the `.git`
//! and the settings in it can lead to any other place: to the history of another project, or to files that
//! git then takes for those of this one.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{command, finish, now};
use crate::workspace::{is_repository, real_path};
use crate::{Error, Result};

/// A folder with files and the folders that git keeps for it. All of them are real paths.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Checkout {
    /// The folder that has the `.git`.
    pub top: PathBuf,
    /// Differs from `common` in a second worktree.
    pub git_dir: PathBuf,
    pub common: PathBuf,
}

impl Checkout {
    /// The one around `dir`, and `None` when there is no repository. The error is a sentence for the user:
    /// git would work in another place, or it does not say where.
    pub(crate) async fn of(dir: &Path) -> Result<Option<Self>> {
        let silent = |why: &str| {
            let (dir, why) = (dir.display(), why.trim());
            Error::Other(format!("git does not say where it works for {dir}: {why}"))
        };
        let dir = real_path(dir).map_err(|e| silent(&e.to_string()))?;
        let Some(top) = with_git(&dir)? else {
            return Ok(None);
        };
        let ask = async |args: &[&str]| finish(command(top, args)?, top, args, None).await;
        let said = ask(&[
            "rev-parse",
            "--is-bare-repository",
            "--git-dir",
            "--git-common-dir",
            "--show-toplevel",
        ])
        .await?;
        let real = |place: &str| real_path(top.join(place)).map_err(|e| silent(&e.to_string()));
        let (git_dir, common) = match said.stdout.lines().collect::<Vec<_>>()[..] {
            ["false", git_dir, common, files] if said.ok => {
                if real(files)? != top {
                    let why = "lead git to the files of another folder";
                    let top = top.display();
                    return Err(Error::Other(format!("the settings of git in {top} {why}")));
                }
                (real(git_dir)?, real(common)?)
            }
            // It has no files here, so git answers the last question with an error.
            ["true", git_dir, common] => (real(git_dir)?, real(common)?),
            _ => return Err(silent(&said.stderr)),
        };

        let entry = top.join(".git");
        let kind = entry.symlink_metadata()?.file_type();
        let is_own = if kind.is_dir() {
            git_dir == real_path(&entry)? && common == git_dir
        } else if kind.is_file() && common == git_dir {
            let args = ["config", "--show-scope", "-z", "--get", "core.worktree"];
            names(&ask(&args).await?.stdout, &git_dir, top)
        } else {
            kind.is_file() && is_worktree(&entry, &git_dir, &common)
        };
        if !is_own {
            // A folder can also have such a file because its owner keeps the rest apart.
            let way_out = match kind.is_file() {
                true => format!(
                    ". Only if you made it so yourself, for example with `git init --separate-git-dir`, say it there: git config core.worktree \"{}\"",
                    top.display()
                ),
                false => String::new(),
            };
            let top = top.display();
            return Err(Error::Other(format!(
                "the `.git` in {top} leads git to another place, and nothing there says that it belongs to this folder{way_out}"
            )));
        }
        for folder in [&git_dir, &common] {
            if let Some(link) = link_in(folder)? {
                let link = link.display();
                return Err(Error::Other(format!(
                    "{link} is a link, so git would take that part of the repository from another place"
                )));
            }
        }
        Ok(Some(Self {
            top: top.into(),
            git_dir,
            common,
        }))
    }

    /// `of` for a caller that cannot wait for a future. Longer than `limit` is an error.
    pub(crate) fn now(dir: &Path, limit: Duration) -> Result<Option<Self>> {
        now(Self::of(dir), limit)
    }
}

/// The folder around `dir` with the `.git` that git takes.
fn with_git(dir: &Path) -> Result<Option<&Path>> {
    for dir in dir.ancestors() {
        if is_repository(dir) {
            return Ok(Some(dir));
        }
        let has = |name: &str| dir.join(name).symlink_metadata().is_ok();
        if has("HEAD") && (has("refs") || has("commondir")) {
            let dir = dir.display();
            return Err(Error::Other(format!(
                "{dir} looks like a git folder itself, so git would not stop at the files in it"
            )));
        }
    }
    Ok(None)
}

/// Git notes in the folder of a second worktree where that is.
fn is_worktree(entry: &Path, git_dir: &Path, common: &Path) -> bool {
    let back = std::fs::read_to_string(git_dir.join("gitdir"));
    let back = back.and_then(|file| real_path(git_dir.join(file.trim_end())));
    back.ok() == real_path(entry).ok() && git_dir.parent() == Some(&common.join("worktrees"))
}

/// The git folder of a submodule names its files in a setting. Another repository has none, or that of its
/// own files.
fn names(setting: &str, git_dir: &Path, top: &Path) -> bool {
    let Some((scope, place)) = setting.split_once('\0') else {
        return false;
    };
    let place = real_path(git_dir.join(place.trim_end_matches('\0')));
    ["local", "worktree"].contains(&scope) && place.is_ok_and(|place| place == top)
}

fn link_in(git_dir: &Path) -> Result<Option<PathBuf>> {
    for inside in std::fs::read_dir(git_dir)? {
        let inside = inside?;
        // People share the folder for hooks. Who starts git looks at those apart from this.
        if inside.file_type()?.is_symlink() && inside.file_name() != "hooks" {
            return Ok(Some(inside.path()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::super::run;
    use super::super::tests::{commit, repo};
    use super::*;

    fn write(file: PathBuf, text: &str) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    /// A folder with the repository `other` and an empty folder `here` in it.
    async fn beside_another() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let home = real_path(dir.path()).unwrap();
        for folder in ["other", "here"] {
            std::fs::create_dir(home.join(folder)).unwrap();
        }
        let other = home.join("other");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "T"],
            &["config", "user.email", "t@example.com"],
        ] {
            git(&other, args).await;
        }
        commit(&other, "private.txt", "x").await;
        (dir, home)
    }

    async fn git(dir: &Path, args: &[&str]) {
        let options = [
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            // A submodule in these tests is a folder on this computer.
            "-c",
            "protocol.file.allow=always",
        ];
        let run = tokio::process::Command::new("git")
            .args(options)
            .args(args)
            .current_dir(dir)
            .output()
            .await
            .unwrap();
        assert!(run.status.success(), "{args:?} {run:?}");
    }

    async fn refused(dir: &Path) -> String {
        Checkout::of(dir).await.unwrap_err().to_string()
    }

    #[tokio::test]
    async fn a_repository_has_its_git_folder_in_it() {
        let dir = repo().await;
        let top = real_path(dir.path()).unwrap();
        std::fs::create_dir_all(top.join("a/b")).unwrap();
        // The sandbox of codex can leave such a one, and git passes it by.
        std::fs::create_dir(top.join("a/.git")).unwrap();
        let git_dir = top.join(".git");
        let own = Checkout {
            top: top.clone(),
            git_dir: git_dir.clone(),
            common: git_dir,
        };
        for inside in ["", "a", "a/b"] {
            let found = Checkout::of(&top.join(inside)).await.unwrap();
            assert_eq!(found.as_ref(), Some(&own), "{inside}");
        }
        let limit = Duration::from_secs(60);
        assert_eq!(Checkout::now(&top, limit).unwrap(), Some(own));
        assert!(refused(&top.join("gone")).await.contains("gone"));
    }

    #[tokio::test]
    async fn without_a_repository_there_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Checkout::of(dir.path()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn worktrees_and_submodules_belong_to_their_folder() {
        let (_kept, home) = beside_another().await;
        let other = home.join("other");
        git(&other, &["worktree", "add", "-q", "../second"]).await;
        let second = Checkout::of(&home.join("second")).await.unwrap().unwrap();
        assert_eq!(second.top, home.join("second"));
        assert_eq!(second.git_dir, other.join(".git/worktrees/second"));
        assert_eq!(second.common, other.join(".git"));

        let outer = home.join("outer");
        std::fs::create_dir(&outer).unwrap();
        git(&outer, &["init", "-q", "-b", "main"]).await;
        git(&outer, &["submodule", "add", "-q", "../other", "sub"]).await;
        let sub = Checkout::of(&outer.join("sub")).await.unwrap().unwrap();
        assert_eq!(sub.top, outer.join("sub"));
        assert_eq!(sub.common, outer.join(".git/modules/sub"));
        // It moves the setting for the files to another file.
        git(&outer.join("sub"), &["sparse-checkout", "init", "--cone"]).await;
        assert_eq!(Checkout::of(&sub.top).await.unwrap(), Some(sub.clone()));
        // And one has worktrees of its own.
        git(&sub.top, &["worktree", "add", "-q", "../../third"]).await;
        let third = Checkout::of(&home.join("third")).await.unwrap().unwrap();
        assert_eq!(third.common, sub.common);
    }

    #[tokio::test]
    async fn a_bare_repository_belongs_to_the_folder_that_it_is_in() {
        let (_kept, home) = beside_another().await;
        let other = home.join("other");
        git(&other, &["config", "core.bare", "true"]).await;
        let found = Checkout::of(&other).await.unwrap().unwrap();
        assert_eq!(
            (found.top, found.common),
            (other.clone(), other.join(".git"))
        );
        write(home.join("here/.git"), "gitdir: ../other/.git\n");
        assert!(refused(&home.join("here")).await.contains("another place"));
        assert!(
            refused(&other.join(".git"))
                .await
                .contains("git folder itself")
        );
    }

    #[tokio::test]
    async fn a_git_file_that_leads_to_another_repository_is_refused() {
        let (_kept, home) = beside_another().await;
        let here = home.join("here");
        std::fs::create_dir(here.join("sub")).unwrap();
        write(here.join(".git"), "gitdir: ../other/.git\n");
        for dir in [&here, &here.join("sub")] {
            let why = refused(dir).await;
            assert!(why.contains(here.to_str().unwrap()), "{why}");
            assert!(!why.contains("other/"), "{why}");
        }
        // Nor does it help to say what the other one does not.
        let args = ["config", "extensions.worktreeConfig", "true"];
        git(&home.join("other"), &args).await;
        write(here.join(".git"), "gitdir: own\n");
        write(here.join("own/HEAD"), "ref: refs/heads/main\n");
        write(here.join("own/commondir"), "../../other/.git\n");
        write(here.join("own/gitdir"), "../.git\n");
        write(
            here.join("own/config.worktree"),
            "[core]\n\tworktree = ..\n",
        );
        // Git itself goes along with it, and so must be kept from it.
        git(&here, &["log"]).await;
        run(&here, &["log"]).await.unwrap_err();
        refused(&here).await;
        write(here.join(".git"), "gitdir: ../gone\n");
        refused(&here).await;
    }

    #[tokio::test]
    async fn settings_that_lead_to_other_files_are_refused() {
        let (_kept, home) = beside_another().await;
        let here = home.join("here");
        git(&here, &["init", "-q"]).await;
        for place in ["../../other", "../..", "../../other/.git"] {
            git(&here, &["config", "core.worktree", place]).await;
            refused(&here).await;
        }
        // With the same words as `git init --work-tree` it is this folder.
        git(&here, &["config", "core.worktree", ".."]).await;
        assert_eq!(Checkout::of(&here).await.unwrap().unwrap().top, here);
    }

    #[tokio::test]
    async fn a_git_folder_that_is_elsewhere_in_part_is_refused() {
        let (_kept, home) = beside_another().await;
        let here = home.join("here");
        git(&here, &["init", "-q", "-b", "main"]).await;
        assert!(Checkout::of(&here).await.unwrap().is_some());
        write(here.join(".git/commondir"), "../../other/.git\n");
        refused(&here).await;
        std::fs::remove_dir_all(here.join(".git")).unwrap();
        // Nothing in there says whose it is, so it could be that of another project.
        git(&here, &["init", "-q", "--separate-git-dir", "../apart"]).await;
        let why = refused(&here).await;
        // The way out that the user reads.
        let way_out = format!("git config core.worktree \"{}\"", here.display());
        assert!(why.ends_with(&way_out), "{why}");
        let top = here.to_str().unwrap();
        git(&here, &["config", "core.worktree", top]).await;
        let found = Checkout::of(&here).await.unwrap().unwrap();
        assert_eq!((found.top, found.common), (here, home.join("apart")));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn links_to_another_git_folder_are_refused() {
        use std::os::unix::fs::symlink;

        let (_kept, home) = beside_another().await;
        let here = home.join("here");
        symlink("../other/.git", here.join(".git")).unwrap();
        refused(&here).await;
        std::fs::remove_file(here.join(".git")).unwrap();
        git(&here, &["init", "-q", "-b", "main"]).await;
        std::fs::remove_dir_all(here.join(".git/refs")).unwrap();
        symlink("../../other/.git/refs", here.join(".git/refs")).unwrap();
        let link = here.join(".git/refs").display().to_string();
        assert!(refused(&here).await.starts_with(&link));
        // The way to the folder itself may be one.
        symlink("other", home.join("link")).unwrap();
        let found = Checkout::of(&home.join("link")).await.unwrap().unwrap();
        assert_eq!(found.top, home.join("other"));
    }
}

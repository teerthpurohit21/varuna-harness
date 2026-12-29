//! A folder without git, lent to several agents at once: a repository of Varuna's own, from which each gets
//! its copy. What the files hold comes from the undo store. That one is only read, because an agent can
//! write into the repository of its copy.

use std::path::{Path, PathBuf};

use super::checkpoint::{Output, create, excluded, run_with, shadow};
use super::is_secret;
use super::state::borrowing;
use crate::vcs::git::{self, LeftOut, OWN};
use crate::workspace::Workspace;
use crate::{Error, Result, state};

/// Goes when it is dropped, unless a copy that needs it is still beside it.
pub(crate) struct Lent {
    /// The folder of the repository. No file is ever laid out in it.
    pub repo: PathBuf,
    /// The user's.
    files: PathBuf,
    /// The commit with the files as they were.
    pub base: String,
    pub left_out: Vec<LeftOut>,
}

impl Lent {
    /// `run` is the folder that the copies come into.
    pub async fn start(workspace: &Workspace, run: &Path) -> Result<Self> {
        let point = create(workspace, "before the agents started", "unknown").await?;
        let repo = run.join(OWN);
        state::folder(&repo)?;
        let too_much = "it is over 2 MB or cannot be read";
        let mut lent = Self {
            repo,
            files: workspace.root().to_path_buf(),
            base: point.id,
            left_out: point
                .skipped
                .into_iter()
                .map(|path| (path.into(), too_much))
                .collect(),
        };
        borrowing(&lent.repo, &shadow(workspace).join("objects")).await?;
        std::fs::write(lent.repo.join(".git/info/exclude"), excluded())?;
        lent.git(&["read-tree", &lent.base]).await?;
        // So that a look at the files does not read each of them.
        lent.git(&["update-index", "-q", "--refresh"]).await?;

        let known = [
            "ls-files",
            "-z",
            "--others",
            "--exclude=.varuna/",
            "--exclude-per-directory=.gitignore",
        ];
        let secrets = lent.names(&known).await?.into_iter();
        let secrets = secrets.filter(|path| is_secret(path));
        lent.left_out
            .extend(secrets.map(|path| (path, "it may hold credentials")));
        Ok(lent)
    }

    /// The repository, with the user's files as if they had been laid out from it.
    async fn git(&self, args: &[&str]) -> Result<Output> {
        let dir = self.repo.join(".git");
        run_with(&dir.join("index"), &dir, &self.files, args, None).await
    }

    async fn names(&self, args: &[&str]) -> Result<Vec<PathBuf>> {
        let said = self.git(args).await?;
        let names = String::from_utf8_lossy(&said.stdout).into_owned();
        let names = names.split('\0').filter(|name| !name.is_empty());
        Ok(names.map(PathBuf::from).collect())
    }

    /// The user's files that are not as they were when this began.
    pub async fn changed(&self) -> Result<Vec<PathBuf>> {
        let args = [
            "ls-files",
            "-z",
            "--others",
            "--modified",
            "--exclude-standard",
        ];
        self.names(&args).await
    }

    /// Bring what changed up to `to` into the user's files: all of it, or nothing when it does not fit
    /// what is there now.
    pub async fn land(&self, to: &str) -> Result<Vec<PathBuf>> {
        let temp = tempfile::tempdir()?;
        let patch = temp.path().join("patch");
        let files = git::patch(&self.repo, &self.base, to, &patch).await?;
        if files.is_empty() {
            return Ok(files);
        }
        let name = patch
            .to_str()
            .ok_or_else(|| Error::Other(format!("{} is not UTF-8", patch.display())))?;
        let done = self.git(&["apply", "--whitespace=nowarn", name]).await?;
        match done.code {
            Some(0) => Ok(files),
            _ => Err(Error::tool(format!("git apply: {}", done.stderr.trim()))),
        }
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        let Some(run) = self.repo.parent() else {
            return;
        };
        let is_other = |entry: std::io::Result<std::fs::DirEntry>| {
            entry.map_or(true, |entry| entry.file_name() != OWN)
        };
        if std::fs::read_dir(run).is_ok_and(|mut found| !found.any(is_other)) {
            // What is left of it is small, and nobody looks for anything in there.
            let _ = std::fs::remove_dir_all(run);
        }
    }
}

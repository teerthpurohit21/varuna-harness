//! Where the copies of a run come from, and where its work goes: the user's repository, or their folder
//! when that is none.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::exec::ignore_state_dir;
use crate::permissions::Lent;
use crate::vcs::git::{self, COPIES, LeftOut};
use crate::workspace::Workspace;
use crate::{Error, Result, process, state};

pub(super) struct Source {
    /// Where git's bookkeeping commands run.
    pub repo: PathBuf,
    /// Top of the user's own files, which no task may change.
    pub checkout: PathBuf,
    /// Path of the workspace inside of them.
    pub prefix: String,
    /// Holds every copy of this run.
    pub root: PathBuf,
    lent: Option<Lent>,
}

/// Each of several agents gets a copy of the files, which git makes, also where the user has no repository.
pub(crate) async fn can_copy(workspace: &Workspace) -> Result<()> {
    let root = workspace.root();
    if git::is_repo(root).await {
        return Ok(());
    }
    let why = if process::find(Path::new("git")).is_none() {
        "and git makes it. Install git".to_owned()
    } else if workspace.is_wide() {
        format!(
            "and {} is too wide for that. Start Varuna in the folder of a project",
            root.display()
        )
    } else {
        return Ok(());
    };
    Err(Error::Other(format!(
        "several agents at once each work in a copy of your files, {why}, or name one agent"
    )))
}

fn folder(workspace: &Workspace, run: &str) -> PathBuf {
    workspace.state_dir().join(COPIES).join(run)
}

impl Source {
    /// The user's repository, for the run with this id.
    pub async fn repository(workspace: &Workspace, run: &str) -> Result<Self> {
        let repo = workspace.root();
        let top = git::run(repo, &["rev-parse", "--show-toplevel"]).await?;
        Ok(Self {
            repo: repo.to_path_buf(),
            checkout: top.into(),
            prefix: git::run(repo, &["rev-parse", "--show-prefix"]).await?,
            root: folder(workspace, run),
            lent: None,
        })
    }

    /// For a team that starts from the files as they are now. Also the commit that holds them, and what
    /// is missing from it.
    pub async fn as_it_is(
        workspace: &Workspace,
        run: &str,
    ) -> Result<(Self, String, Vec<LeftOut>)> {
        if git::is_repo(workspace.root()).await {
            ignore_state_dir(workspace.root()).await?;
            let source = Self::repository(workspace, run).await?;
            let (base, left_out) = git::snapshot(&source.repo).await?;
            return Ok((source, base, left_out));
        }
        let root = folder(workspace, run);
        let mut lent = Lent::start(workspace, &root).await?;
        let (base, left_out) = (lent.base.clone(), std::mem::take(&mut lent.left_out));
        let source = Self {
            repo: lent.repo.clone(),
            checkout: workspace.root().to_path_buf(),
            prefix: String::new(),
            root,
            lent: Some(lent),
        };
        Ok((source, base, left_out))
    }

    /// Whether the user can look at a branch of this run.
    pub fn has_branches(&self) -> bool {
        self.lent.is_none()
    }

    /// What is changed in the user's files now, to see whether a task touched them.
    pub async fn state(&self) -> Result<BTreeMap<String, String>> {
        let changed = match &self.lent {
            Some(lent) => lent.changed().await?,
            None => git::changed_files(&self.checkout).await?,
        };
        let mut state = BTreeMap::new();
        for path in changed {
            let stamp = match self.checkout.join(&path).symlink_metadata() {
                Ok(meta) => format!("{:?} {}", meta.modified(), meta.len()),
                Err(_) => "gone".into(),
            };
            state.insert(path.display().to_string(), stamp);
        }
        if self.lent.is_none() {
            let head = git::run(&self.checkout, &["rev-parse", "HEAD"]).await?;
            state.insert("HEAD".into(), head);
        }
        Ok(state)
    }

    /// Bring what changed between `base` and `branch` into the user's files, all of it or nothing.
    pub async fn land(&self, base: &str, branch: &str) -> Result<Vec<PathBuf>> {
        match &self.lent {
            Some(lent) => lent.land(branch).await,
            None => git::land(&self.repo, base, branch).await,
        }
    }

    /// Where the user finds what is on `branch`. Without a repository of their own that is a folder.
    pub async fn shown(&self, branch: &str) -> String {
        if self.has_branches() {
            return format!("on branch {branch}");
        }
        let folder = self.root.join("finished");
        let laid_out = async {
            // Before anything can fail: while it is there, the repository stays.
            state::folder(&folder)?;
            let path = folder.to_str();
            let path = path.ok_or_else(|| Error::Other("its name is not UTF-8".into()))?;
            let args = ["worktree", "add", "-q", "--detach", "--", path, branch];
            git::run(&self.repo, &git::unattended(&self.repo, &args).await).await
        };
        match laid_out.await {
            Ok(_) => format!("in {}", folder.display()),
            Err(error) => format!(
                "on branch {branch} of the repository in {}, because it could not be laid out: {error}",
                self.repo.display()
            ),
        }
    }

    /// Takes away a branch whose work is in the user's files.
    pub async fn forget(&self, branch: &str) -> Result<()> {
        if self.has_branches() {
            git::run(&self.repo, &["branch", "-D", "--", branch]).await?;
        }
        Ok(())
    }
}

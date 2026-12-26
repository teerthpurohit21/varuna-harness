//! Thin wrappers over the `git` binary. Failures keep git's own message.

use std::path::{Path, PathBuf};

use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum MergeOutcome {
    /// New commit id.
    Merged(String),
    AlreadyUpToDate,
    /// The merge was aborted and the tree is as it was; the branch is kept.
    Conflict(Vec<PathBuf>),
}

pub async fn is_repo(_dir: &Path) -> bool {
    todo!("group F")
}

/// Run git and return trimmed stdout.
pub async fn run(_dir: &Path, _args: &[&str]) -> Result<String> {
    todo!("group F")
}

pub async fn current_branch(_dir: &Path) -> Result<String> {
    todo!("group F")
}

/// Working tree plus index against HEAD, including untracked files.
pub async fn diff(_dir: &Path) -> Result<String> {
    todo!("group F")
}

pub async fn changed_files(_dir: &Path) -> Result<Vec<PathBuf>> {
    todo!("group F")
}

/// Commit exactly these paths; anything else staged stays staged. Returns the commit id.
pub async fn commit_paths(_dir: &Path, _paths: &[PathBuf], _message: &str) -> Result<String> {
    todo!("group F")
}

pub async fn worktree_add(_repo: &Path, _path: &Path, _branch: &str, _base: &str) -> Result<()> {
    todo!("group F")
}

/// Refuses when the worktree has uncommitted changes, unless `force`.
pub async fn worktree_remove(_repo: &Path, _path: &Path, _force: bool) -> Result<()> {
    todo!("group F")
}

/// Merge `branch` into the branch checked out at `dir`.
pub async fn merge(_dir: &Path, _branch: &str, _message: &str) -> Result<MergeOutcome> {
    todo!("group F")
}
